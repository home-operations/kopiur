use super::*;

/// The migrated `kopiur_snapshot_consecutive_failures` / `kopiur_snapshots_live`
/// gauges derive from the Snapshot store per (namespace, policy) — labels stay
/// {namespace, name} with name = the policy name — and their series disappear
/// with the last Snapshot CR (the #172/#175 property the old sync gauges lacked).
#[test]
fn migrated_policy_gauges_derive_from_store_and_disappear() {
    let m = Metrics::new();
    let succeeded = snapshot_cr(
        "apps",
        "db-1",
        Some("daily"),
        succeeded_status(100, 10, "2026-05-24T00:00:00Z"),
    );
    let failed = snapshot_cr(
        "apps",
        "db-2",
        Some("daily"),
        serde_json::json!({
            "phase": "Failed",
            "timing": { "endTime": END_TIME },
        }),
    );
    // Non-terminal: counts toward live, never toward the streak.
    let running = snapshot_cr(
        "apps",
        "db-3",
        Some("daily"),
        serde_json::json!({ "phase": "Running" }),
    );
    // A discovered Snapshot (no policyRef) participates in NEITHER gauge.
    let discovered = snapshot_cr(
        "apps",
        "disc",
        None,
        serde_json::json!({ "phase": "Discovered" }),
    );

    let (reader, mut writer) = reflector::store::<Snapshot>();
    for cr in [&succeeded, &failed, &running, &discovered] {
        writer.apply_watcher_event(&watcher::Event::Apply(cr.clone()));
    }
    let (_, repos, crepos, restores, policies) = empty_stores();
    m.register_resource_observers(ResourceStores {
        snapshots: reader,
        repositories: repos.0,
        cluster_repositories: crepos.0,
        restores: restores.0,
        policies: policies.0,
    });

    let text = String::from_utf8(m.gather()).unwrap();
    assert_eq!(
        series_value(
            &text,
            "kopiur_snapshot_consecutive_failures",
            &["namespace=\"apps\"", "name=\"daily\""],
        )
        .as_deref(),
        Some("1"),
        "trailing Failed after the Succeeded one: {text}"
    );
    assert_eq!(
        series_value(
            &text,
            "kopiur_snapshots_live",
            &["namespace=\"apps\"", "name=\"daily\""],
        )
        .as_deref(),
        Some("3"),
        "all three policyRef'd CRs count as live: {text}"
    );
    // The policy-less Snapshot minted no series of its own.
    assert!(
        series_value(&text, "kopiur_snapshots_live", &["name=\"disc\""]).is_none(),
        "{text}"
    );

    // Delete every Snapshot of the policy: both series vanish (no lingering
    // 0 — the defect class the sync gauges had).
    for cr in [succeeded, failed, running] {
        writer.apply_watcher_event(&watcher::Event::Delete(cr));
    }
    let after = String::from_utf8(m.gather()).unwrap();
    assert!(
        series_value(
            &after,
            "kopiur_snapshot_consecutive_failures",
            &["name=\"daily\""]
        )
        .is_none(),
        "{after}"
    );
    assert!(
        series_value(&after, "kopiur_snapshots_live", &["name=\"daily\""]).is_none(),
        "{after}"
    );
}
