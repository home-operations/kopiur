use super::*;

#[test]
fn metrics_register_and_export_under_kopiur_namespace() {
    let m = Metrics::new();
    m.record_reconcile("Snapshot", 0.1);
    m.record_error("Snapshot", "transient");
    m.inc_orphaned_snapshot("ns");
    m.inc_work_spec_cms_swept(1);
    m.inc_projected_secrets_swept(1);
    let policy: kopiur_api::SnapshotPolicy = with_uid(
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "metadata": { "name": "db", "namespace": "ns" },
            "spec": { "repository": { "name": "nas" } },
        }))
        .expect("valid SnapshotPolicy"),
        "u-db",
    );
    let repo = with_uid(repository_cr("ns", "nas", "Ready"), "u-nas");
    m.set_snapshot_verified(&policy, 1_700_000_000);
    m.set_repository_maintenance_configured(&repo, false);

    // The per-Snapshot series now come from a store, not a setter.
    let (_, _, crepos, restores) = empty_stores();
    let snaps = make_store(vec![snapshot_cr(
        "ns",
        "db",
        Some("daily"),
        succeeded_status(1234, 5, END_TIME),
    )]);
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            policies: make_store(vec![policy]).0,
            repositories: make_store(vec![repo]).0,
            ..ResourceStores::empty()
        },
    );
    // The Prometheus exporter appends `_total` to counters.
    assert!(
        text.contains("kopiur_controller_reconciliations_total"),
        "{text}"
    );
    assert!(text.contains("kopiur_orphaned_snapshots_total"), "{text}");
    assert!(text.contains("kopiur_work_spec_cms_swept_total"), "{text}");
    assert!(
        text.contains("kopiur_projected_secrets_swept_total"),
        "{text}"
    );
    assert!(text.contains("kopiur_resource_phase"), "{text}");
    assert!(text.contains("kopiur_snapshot_size_bytes"), "{text}");
    assert!(
        text.contains("kopiur_snapshot_verified_timestamp_seconds"),
        "{text}"
    );
    assert!(
        text.contains("kopiur_repository_maintenance_configured"),
        "{text}"
    );
}

#[test]
fn backup_refusals_export_with_the_reason_label() {
    // The refusal counter is the dashboard-visible side of a policy
    // refusal (read-only repo / ungated privileged mover) — the reconcile
    // itself returns Ok, so kopiur_controller_reconcile_errors_total never
    // sees it and this counter is the only aggregate signal.
    let m = Metrics::new();
    let snap = with_uid(
        snapshot_cr("apps", "db-daily", None, serde_json::Value::Null),
        "u",
    );
    m.inc_backup_refused(&snap, "RepositoryReadOnly");
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: make_store(vec![snap]).0,
            ..ResourceStores::empty()
        },
    );
    assert!(text.contains("kopiur_snapshot_refusals_total"), "{text}");
    assert!(text.contains("reason=\"RepositoryReadOnly\""), "{text}");
    assert!(text.contains("name=\"db-daily\""), "{text}");
}

#[test]
fn completion_counter_exports_with_labels() {
    let m = Metrics::new();
    m.inc_snapshot_completed("succeeded", "apps", Some("daily"));
    m.inc_snapshot_completed("failed", "apps", None);
    let text = String::from_utf8(m.gather()).unwrap();
    assert!(text.contains("kopiur_snapshots_completed_total"), "{text}");
    let succ = text
        .lines()
        .find(|l| {
            l.starts_with("kopiur_snapshots_completed_total{") && l.contains("result=\"succeeded\"")
        })
        .unwrap();
    assert!(succ.contains("policy=\"daily\""), "{succ}");
    assert!(succ.contains("namespace=\"apps\""), "{succ}");
    // A policy-less failure omits the policy label.
    let fail = text
        .lines()
        .find(|l| {
            l.starts_with("kopiur_snapshots_completed_total{") && l.contains("result=\"failed\"")
        })
        .unwrap();
    assert!(!fail.contains("policy="), "{fail}");
}
