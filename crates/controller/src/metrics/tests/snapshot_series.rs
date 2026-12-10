use super::*;

/// What the mover writes for a deduped run: terminal, with real timing from
/// its own clock, but NO `snapshot` and NO `stats` — it owns no manifest.
fn unchanged_status(end_time: &str) -> serde_json::Value {
    serde_json::json!({
        "phase": "Unchanged",
        "timing": { "endTime": end_time, "durationSeconds": 2 },
    })
}

fn cluster_repository_cr(name: &str, phase: &str) -> ClusterRepository {
    cluster_repository_cr_with_status(name, serde_json::json!({ "phase": phase }))
}

fn restore_cr(ns: &str, name: &str, phase: &str) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "t" } },
        },
        "status": { "phase": phase },
    }))
    .expect("valid Restore")
}

/// A live Succeeded Snapshot emits exactly one phase line (value 1,
/// phase="Succeeded", policy=…), never a 0-valued phase series, plus the stat
/// series carrying the policy label.
#[test]
fn unchanged_advances_last_success_but_not_the_size_gauges() {
    // #351, and the single most user-visible half of it: without this the
    // last-success timestamp freezes and `KopiurBackupStale` pages for a
    // source that simply is not changing.
    let dedup = snapshot_cr(
        "ns",
        "b2",
        Some("p"),
        unchanged_status("2026-08-05T02:00:00Z"),
    );
    assert!(
        snapshot_success_unix(&dedup).is_some(),
        "an Unchanged run must advance the last-backup-success timestamp"
    );

    // But it must NOT win `latest_per_policy`, which drives the size /
    // duration / file gauges: it has no stats, so letting it win would blank
    // those series out for a healthy policy.
    let real = snapshot_cr(
        "ns",
        "b1",
        Some("p"),
        succeeded_status(4096, 7, "2026-08-05T01:00:00Z"),
    );
    let latest = latest_per_policy(&[Arc::new(real), Arc::new(dedup)]);
    assert_eq!(latest.len(), 1);
    assert_eq!(
        latest[0].size_bytes,
        Some(4096),
        "the size gauge must keep describing the last snapshot that exists"
    );
}

#[test]
fn unchanged_keeps_the_policy_healthy() {
    // Skipping Unchanged here (the old `_ => continue`) left the last FAILED
    // run as the winning terminal observation forever, so the policy stayed
    // pinned unhealthy and `KopiurSnapshotFailed`'s recovery gate could never
    // clear.
    let failed = snapshot_cr(
        "ns",
        "older",
        Some("p"),
        serde_json::json!({ "phase": "Failed" }),
    );
    let mut dedup = snapshot_cr(
        "ns",
        "newer",
        Some("p"),
        unchanged_status("2026-08-05T02:00:00Z"),
    );
    // `policy_backup_health` picks the winner by creationTimestamp.
    dedup.metadata.creation_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        k8s_openapi::jiff::Timestamp::now(),
    ));
    let health = policy_backup_health(&[Arc::new(failed), Arc::new(dedup)]);
    assert_eq!(health.len(), 1);
    assert!(
        health[0].healthy,
        "a policy whose newest terminal run is Unchanged is healthy"
    );
}

#[test]
fn succeeded_snapshot_emits_single_active_phase_and_stats() {
    let m = Metrics::new();
    let (_, repos, crepos, restores, policies) = empty_stores();
    let snaps = make_store(vec![snapshot_cr(
        "apps",
        "db",
        Some("daily"),
        succeeded_status(4321, 42, END_TIME),
    )]);
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            repositories: repos.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            policies: policies.0,
        },
    );

    let phase_lines: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("kopiur_resource_phase{") && l.contains("name=\"db\""))
        .collect();
    assert_eq!(phase_lines.len(), 1, "exactly one phase series: {text}");
    let line = phase_lines[0];
    assert!(line.contains("phase=\"Succeeded\""), "{line}");
    assert!(line.contains("policy=\"daily\""), "{line}");
    assert!(line.trim_end().ends_with(" 1"), "active phase is 1: {line}");
    // No 0-valued phase series for any inactive phase.
    assert!(
        !text.lines().any(|l| l.starts_with("kopiur_resource_phase{")
            && l.contains("name=\"db\"")
            && l.trim_end().ends_with(" 0")),
        "no 0-valued phase series: {text}"
    );

    // Stat series present, carrying the policy label + the mover-recorded endTime.
    for metric in [
        "kopiur_snapshot_size_bytes",
        "kopiur_snapshot_files",
        "kopiur_snapshot_duration_seconds",
        "kopiur_snapshot_last_success_timestamp_seconds",
    ] {
        let l = text
            .lines()
            .find(|l| l.starts_with(&format!("{metric}{{")) && l.contains("name=\"db\""))
            .unwrap_or_else(|| panic!("missing {metric}: {text}"));
        assert!(l.contains("policy=\"daily\""), "{l}");
    }
    // last_success is the endTime, not now().
    let ts_line = text
        .lines()
        .find(|l| l.starts_with("kopiur_snapshot_last_success_timestamp_seconds{"))
        .unwrap();
    assert!(
        ts_line.trim_end().ends_with(&END_UNIX.to_string()),
        "{ts_line}"
    );
}

/// The #172/#175 regression pin: after the Snapshot CR is deleted, every one of
/// its series is absent on the next collection (a sync gauge could only zero
/// them, never drop them).
#[test]
fn deleted_snapshot_series_disappear() {
    let m = Metrics::new();
    let cr = snapshot_cr(
        "apps",
        "db",
        Some("daily"),
        succeeded_status(4321, 42, END_TIME),
    );
    let (reader, mut writer) = reflector::store::<Snapshot>();
    writer.apply_watcher_event(&watcher::Event::Apply(cr.clone()));
    let (_, repos, crepos, restores, policies) = empty_stores();
    m.register_resource_observers(ResourceStores {
        snapshots: reader,
        repositories: repos.0,
        cluster_repositories: crepos.0,
        restores: restores.0,
        policies: policies.0,
    });

    let before = String::from_utf8(m.gather()).unwrap();
    assert!(
        before.contains("name=\"db\""),
        "present before delete: {before}"
    );

    // Delete the CR from the store the callbacks read.
    writer.apply_watcher_event(&watcher::Event::Delete(cr));
    let after = String::from_utf8(m.gather()).unwrap();
    assert!(
        !after.contains("name=\"db\""),
        "all series for the deleted Snapshot must disappear: {after}"
    );
}

/// A discovered Snapshot (no policyRef) gets no `policy` label and never feeds
/// the per-policy family.
#[test]
fn snapshot_without_policyref_omits_policy_label() {
    let m = Metrics::new();
    let (_, repos, crepos, restores, policies) = empty_stores();
    let snaps = make_store(vec![snapshot_cr(
        "apps",
        "orphan",
        None,
        succeeded_status(50, 5, END_TIME),
    )]);
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            repositories: repos.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            policies: policies.0,
        },
    );
    let phase_line = text
        .lines()
        .find(|l| l.starts_with("kopiur_resource_phase{") && l.contains("name=\"orphan\""))
        .unwrap();
    assert!(
        !phase_line.contains("policy="),
        "no policy label: {phase_line}"
    );
    assert!(
        !text.contains("kopiur_policy_last_backup"),
        "no per-policy family for a policy-less snapshot: {text}"
    );
}

/// Repository / ClusterRepository / Restore each emit a phase series with their
/// kind and no `policy` label.
#[test]
fn repo_cluster_restore_emit_phase_without_policy() {
    let m = Metrics::new();
    let snaps: (Store<Snapshot>, Writer<Snapshot>) = make_store(vec![]);
    let repos = make_store(vec![repository_cr("ns", "nas", "Ready")]);
    let crepos = make_store(vec![cluster_repository_cr("shared", "Ready")]);
    let restores = make_store(vec![restore_cr("ns", "rst", "Restoring")]);
    let policies: StorePair<SnapshotPolicy> = make_store(vec![]);
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            repositories: repos.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            policies: policies.0,
        },
    );
    for (kind, name) in [
        ("Repository", "nas"),
        ("ClusterRepository", "shared"),
        ("Restore", "rst"),
    ] {
        let line = text
            .lines()
            .find(|l| {
                l.starts_with("kopiur_resource_phase{")
                    && l.contains(&format!("kind=\"{kind}\""))
                    && l.contains(&format!("name=\"{name}\""))
            })
            .unwrap_or_else(|| panic!("missing {kind}/{name}: {text}"));
        assert!(
            !line.contains("policy="),
            "{kind} has no policy label: {line}"
        );
        assert!(line.trim_end().ends_with(" 1"), "{line}");
    }
}
