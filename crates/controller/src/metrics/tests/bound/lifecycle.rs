use super::*;

/// The objects every bound metric is recorded against.
struct Objects {
    snapshot: Snapshot,
    policy: SnapshotPolicy,
    schedule: SnapshotSchedule,
    repo: Repository,
    crepo: ClusterRepository,
    restore: Restore,
    maintenance: Maintenance,
}

fn objects() -> Objects {
    Objects {
        snapshot: with_uid(
            snapshot_cr("apps", "db-1", Some("daily"), serde_json::Value::Null),
            "u-snap",
        ),
        policy: policy_cr("apps", "daily", "u-pol"),
        schedule: schedule_cr("apps", "nightly", "u-sched"),
        repo: with_uid(repository_cr("apps", "nas", "Ready"), "u-repo"),
        crepo: with_uid(
            cluster_repository_cr_with_status("shared", serde_json::Value::Null),
            "u-crepo",
        ),
        restore: restore_cr("apps", "rs-1", "u-restore"),
        maintenance: maintenance_cr("apps", "nas-maint", "u-maint"),
    }
}

/// Record every bound metric once, through the same `Metrics` methods the
/// reconcilers call.
fn record_all(m: &Metrics, o: &Objects) {
    use kopiur_api::seed::SeedMode;
    m.set_snapshot_verified(&o.policy, 1_700_000_000);
    m.inc_snapshots_adopted(&o.policy, 3);
    m.inc_schedule_backup_created(&o.schedule);
    m.inc_backup_refused(&o.snapshot, "RepositoryReadOnly");
    m.inc_health_probe_failure(&o.repo, "vanished");
    m.inc_breaker_trip(&o.crepo, "unreachable");
    m.inc_repository_seed(&o.repo, SeedMode::Blob, SeedOutcomeLabel::Seeded);
    m.set_repo_size_bytes(&o.repo, 4096);
    m.set_repo_catalog(&o.crepo, Some(42), Some(7), Some(3));
    m.set_repository_maintenance_configured(&o.crepo, true);
    m.set_restore_duration(&o.restore, 90);
    m.set_maintenance_reclaimed_bytes(&o.maintenance, 512);
}

/// Every bound metric: its exported name, exact labels and value after
/// [`record_all`]. The labels are the ones the sync instruments exported
/// before, so dashboards and alerts keep matching.
const EXPECTED: &[(&str, &[&str], &str)] = &[
    (
        "kopiur_snapshot_verified_timestamp_seconds",
        &["name=daily", "namespace=apps"],
        "1700000000",
    ),
    (
        "kopiur_snapshots_adopted_total",
        &["namespace=apps", "policy=daily"],
        "3",
    ),
    (
        "kopiur_schedule_snapshots_created_total",
        &["name=nightly", "namespace=apps"],
        "1",
    ),
    (
        "kopiur_snapshot_refusals_total",
        &["name=db-1", "namespace=apps", "reason=RepositoryReadOnly"],
        "1",
    ),
    (
        "kopiur_repository_health_probe_failures_total",
        &[
            "kind=Repository",
            "name=nas",
            "namespace=apps",
            "outcome=vanished",
        ],
        "1",
    ),
    (
        "kopiur_repository_breaker_trips_total",
        &[
            "kind=ClusterRepository",
            "name=shared",
            "namespace=",
            "probe_kind=unreachable",
        ],
        "1",
    ),
    (
        "kopiur_repository_seed_total",
        &[
            "kind=Repository",
            "mode=blob",
            "name=nas",
            "namespace=apps",
            "outcome=seeded",
        ],
        "1",
    ),
    (
        "kopiur_repo_size_bytes",
        &["name=nas", "namespace=apps"],
        "4096",
    ),
    (
        "kopiur_repo_snapshot_count",
        &["name=shared", "namespace="],
        "42",
    ),
    (
        "kopiur_repo_discovered_snapshots",
        &["name=shared", "namespace="],
        "7",
    ),
    (
        "kopiur_repo_foreign_snapshots",
        &["name=shared", "namespace="],
        "3",
    ),
    (
        "kopiur_repository_maintenance_configured",
        &["kind=ClusterRepository", "name=shared", "namespace="],
        "1",
    ),
    (
        "kopiur_restore_duration_seconds",
        &["name=rs-1", "namespace=apps"],
        "90",
    ),
    (
        "kopiur_maintenance_last_reclaimed_bytes",
        &["name=nas-maint", "namespace=apps"],
        "512",
    ),
];

/// The whole defect class in one test: every bound metric is exported with
/// its old labels while its object exists, and EVERY one is gone at the next
/// collection after its object is deleted. A sync instrument would fail the
/// second half — it re-exports its last value until the process restarts.
#[test]
fn every_bound_series_lives_exactly_as_long_as_its_object() {
    let m = Metrics::new();
    let mut w = World::registered(&m);
    let o = objects();
    apply(&mut w.snapshots, &o.snapshot);
    apply(&mut w.policies, &o.policy);
    apply(&mut w.schedules, &o.schedule);
    apply(&mut w.repositories, &o.repo);
    apply(&mut w.cluster_repositories, &o.crepo);
    apply(&mut w.restores, &o.restore);
    apply(&mut w.maintenances, &o.maintenance);
    record_all(&m, &o);

    let live = text(&m);
    for (metric, want_labels, want_value) in EXPECTED {
        let got = lines(&live, metric);
        assert_eq!(got.len(), 1, "{metric}: want one series\n{live}");
        assert_eq!(labels(got[0]), *want_labels, "{metric} labels\n{live}");
        assert_eq!(value(got[0]), *want_value, "{metric} value\n{live}");
    }

    delete(&mut w.snapshots, &o.snapshot);
    delete(&mut w.policies, &o.policy);
    delete(&mut w.schedules, &o.schedule);
    delete(&mut w.repositories, &o.repo);
    delete(&mut w.cluster_repositories, &o.crepo);
    delete(&mut w.restores, &o.restore);
    delete(&mut w.maintenances, &o.maintenance);

    let gone = text(&m);
    for (metric, _, _) in EXPECTED {
        assert!(
            lines(&gone, metric).is_empty(),
            "{metric} outlived its object\n{gone}"
        );
    }
}

/// Deleting one repository drops only its series; a sibling keeps its own.
#[test]
fn deleting_one_object_leaves_its_siblings_series() {
    let m = Metrics::new();
    let mut w = World::registered(&m);
    let nas = with_uid(repository_cr("apps", "nas", "Ready"), "u-nas");
    let s3 = with_uid(repository_cr("apps", "s3", "Ready"), "u-s3");
    apply(&mut w.repositories, &nas);
    apply(&mut w.repositories, &s3);
    m.set_repo_size_bytes(&nas, 1);
    m.set_repo_size_bytes(&s3, 2);

    delete(&mut w.repositories, &nas);
    let t = text(&m);
    let got = lines(&t, "kopiur_repo_size_bytes");
    assert_eq!(got.len(), 1, "{t}");
    assert!(got[0].contains("name=\"s3\""), "{t}");
}

/// A policy deleted and recreated under the same name is a NEW object: it
/// must not inherit the old one's verified timestamp, which would hold off a
/// staleness alert for a policy that has never been verified.
#[test]
fn a_same_name_recreate_does_not_inherit_the_old_series() {
    let m = Metrics::new();
    let mut w = World::registered(&m);
    let old = policy_cr("apps", "daily", "u-old");
    apply(&mut w.policies, &old);
    m.set_snapshot_verified(&old, 1_700_000_000);

    delete(&mut w.policies, &old);
    apply(&mut w.policies, &policy_cr("apps", "daily", "u-new"));
    let t = text(&m);
    assert!(
        lines(&t, "kopiur_snapshot_verified_timestamp_seconds").is_empty(),
        "{t}"
    );
}

/// A record from a reconcile that raced the deletion (the object is already
/// out of the store) is never exported.
#[test]
fn a_record_for_an_already_deleted_object_is_not_exported() {
    let m = Metrics::new();
    let _w = World::registered(&m);
    let gone = restore_cr("apps", "rs-1", "u-restore");
    m.set_restore_duration(&gone, 90);
    let t = text(&m);
    assert!(
        lines(&t, "kopiur_restore_duration_seconds").is_empty(),
        "{t}"
    );
}

/// A bound counter is cumulative across records, like the sync counter it
/// replaces, and keeps its extra labels apart.
#[test]
fn a_bound_counter_accumulates_per_label_set() {
    let m = Metrics::new();
    let mut w = World::registered(&m);
    let snap = with_uid(
        snapshot_cr("apps", "db-1", None, serde_json::Value::Null),
        "u",
    );
    apply(&mut w.snapshots, &snap);
    m.inc_backup_refused(&snap, "RepositoryReadOnly");
    m.inc_backup_refused(&snap, "RepositoryReadOnly");
    m.inc_backup_refused(&snap, "PrivilegedMoverNotPermitted");

    let t = text(&m);
    let got = lines(&t, "kopiur_snapshot_refusals_total");
    assert_eq!(got.len(), 2, "{t}");
    let read_only = got
        .iter()
        .find(|l| l.contains("RepositoryReadOnly"))
        .expect("read-only series");
    assert_eq!(value(read_only), "2", "{t}");
}
