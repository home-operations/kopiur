use super::*;

/// A Snapshot parked behind a not-Ready repository: Pending with the Ready
/// condition carrying reason `RepositoryNotReady`.
fn gated_snapshot(ns: &str, name: &str, policy: Option<&str>) -> Snapshot {
    snapshot_cr(
        ns,
        name,
        policy,
        serde_json::json!({
            "phase": "Pending",
            "conditions": [{
                "type": "Ready",
                "status": "False",
                "reason": "RepositoryNotReady",
                "message": "waiting for the repository",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            }],
        }),
    )
}

/// A Snapshot parked by the pool gate: `RepositorySlotAvailable=False` plus
/// the park-time `status.resolved.repository` pin the gauge labels from.
fn queued_snapshot(ns: &str, name: &str, repo: &str) -> Snapshot {
    snapshot_cr(
        ns,
        name,
        Some("daily"),
        serde_json::json!({
            "phase": "Pending",
            "resolved": { "repository": { "kind": "Repository", "name": repo, "namespace": ns } },
            "conditions": [{
                "type": "RepositorySlotAvailable",
                "status": "False",
                "reason": "WaitingForSlot",
                "message": "waiting for a mover slot",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            }],
        }),
    )
}

#[test]
fn waiting_for_slot_predicate_keys_on_the_condition_not_the_phase() {
    assert!(waiting_for_slot(&queued_snapshot("apps", "q1", "nas")));
    // A Pending Snapshot held for a DIFFERENT reason is NOT pool-queued —
    // the whole point of keying on the condition rather than the phase.
    assert!(!waiting_for_slot(&gated_snapshot(
        "apps",
        "g",
        Some("daily")
    )));
    // Admitted: the condition flipped True.
    let admitted = snapshot_cr(
        "apps",
        "a",
        Some("daily"),
        serde_json::json!({
            "phase": "Running",
            "conditions": [{
                "type": "RepositorySlotAvailable",
                "status": "True",
                "reason": "SlotAcquired",
                "message": "holding a mover slot",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            }],
        }),
    );
    assert!(!waiting_for_slot(&admitted));
    // Never parked: no condition at all.
    let mut bare = snapshot_cr("apps", "bare", None, serde_json::json!({}));
    bare.status = None;
    assert!(!waiting_for_slot(&bare));
}

#[test]
fn a_terminal_snapshot_never_counts_as_queued_even_carrying_a_stale_false() {
    // The bound on the one path that can strand the condition: the
    // Job-creation status patch failing AFTER the Job was applied. That
    // Snapshot keeps `RepositorySlotAvailable=False` and can never shed it
    // (the next reconcile sees the Job and returns before the gate), so
    // without the terminal check the gauge would emit 1 for it forever.
    for phase in ["Succeeded", "Failed", "Unchanged", "Discovered"] {
        let stranded = snapshot_cr(
            "apps",
            "stranded",
            Some("daily"),
            serde_json::json!({
                "phase": phase,
                "conditions": [{
                    "type": "RepositorySlotAvailable",
                    "status": "False",
                    "reason": "WaitingForSlot",
                    "message": "waiting for a mover slot",
                    "lastTransitionTime": "2026-01-01T00:00:00Z",
                }],
            }),
        );
        assert!(!waiting_for_slot(&stranded), "phase={phase}");
    }
    // Still in flight ⇒ genuinely queued, condition honored.
    for phase in ["Pending", "Running"] {
        let queued = snapshot_cr(
            "apps",
            "queued",
            Some("daily"),
            serde_json::json!({
                "phase": phase,
                "conditions": [{
                    "type": "RepositorySlotAvailable",
                    "status": "False",
                    "reason": "WaitingForSlot",
                    "message": "waiting for a mover slot",
                    "lastTransitionTime": "2026-01-01T00:00:00Z",
                }],
            }),
        );
        assert!(waiting_for_slot(&queued), "phase={phase}");
    }
}

#[test]
fn a_succeeded_snapshot_with_a_stale_park_emits_no_series() {
    // Same bound, asserted through the actual exposition rather than the
    // predicate: the contract is "the series drains to absence".
    let m = Metrics::new();
    let (reader, mut writer) = reflector::store::<Snapshot>();
    let mut stranded = queued_snapshot("apps", "stranded", "nas");
    stranded.status.as_mut().unwrap().phase = Some(SnapshotPhase::Succeeded);
    writer.apply_watcher_event(&watcher::Event::Apply(stranded));
    let (_, repos, crepos, restores, policies) = empty_stores();
    m.register_resource_observers(ResourceStores {
        snapshots: reader,
        repositories: repos.0,
        cluster_repositories: crepos.0,
        restores: restores.0,
        policies: policies.0,
    });
    let text = String::from_utf8(m.gather()).unwrap();
    assert!(
        !text.contains("kopiur_snapshot_waiting_for_slot{"),
        "a Succeeded run carrying a stale park must emit NO series: {text}"
    );
}

#[test]
fn waiting_for_slot_emits_one_series_per_queued_snapshot() {
    // Per-CR: two runs queued behind ONE repository must be two series, or
    // `sum by (repository)` could never be the queue depth it documents.
    let m = Metrics::new();
    let (reader, mut writer) = reflector::store::<Snapshot>();
    for cr in [
        queued_snapshot("apps", "q1", "nas"),
        queued_snapshot("apps", "q2", "nas"),
    ] {
        writer.apply_watcher_event(&watcher::Event::Apply(cr));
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
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("kopiur_snapshot_waiting_for_slot{"))
        .collect();
    assert_eq!(lines.len(), 2, "one series per queued Snapshot: {text}");
    for l in &lines {
        assert!(l.contains("repository=\"nas\""), "{l}");
        assert!(l.contains("repository_kind=\"Repository\""), "{l}");
        assert!(l.contains("namespace=\"apps\""), "{l}");
        assert!(l.trim_end().ends_with(" 1"), "{l}");
    }
}

#[test]
fn waiting_for_slot_series_disappear_once_admitted() {
    // Store-backed: the whole reason this is an OBSERVABLE gauge. A sync
    // gauge could only zero the series, leaving a stale line per Snapshot
    // that was ever queued (#172/#175).
    let m = Metrics::new();
    let (reader, mut writer) = reflector::store::<Snapshot>();
    let cr = queued_snapshot("apps", "q1", "nas");
    writer.apply_watcher_event(&watcher::Event::Apply(cr.clone()));
    let (_, repos, crepos, restores, policies) = empty_stores();
    m.register_resource_observers(ResourceStores {
        snapshots: reader,
        repositories: repos.0,
        cluster_repositories: crepos.0,
        restores: restores.0,
        policies: policies.0,
    });
    assert!(
        String::from_utf8(m.gather())
            .unwrap()
            .contains("kopiur_snapshot_waiting_for_slot{")
    );

    writer.apply_watcher_event(&watcher::Event::Delete(cr));
    let text = String::from_utf8(m.gather()).unwrap();
    assert!(
        !text.contains("kopiur_snapshot_waiting_for_slot{"),
        "the series must be ABSENT, not 0: {text}"
    );
}

#[test]
fn waiting_for_slot_falls_back_to_the_unknown_bucket_when_unpinned() {
    use opentelemetry::Value;
    // A run parked by an older kopiur (or before the park-time pin landed)
    // must still be countable — as "unknown", never as a per-repo guess.
    let attrs = waiting_for_slot_attrs(&snapshot_cr(
        "apps",
        "legacy",
        None,
        serde_json::json!({
            "phase": "Pending",
            "conditions": [{
                "type": "RepositorySlotAvailable",
                "status": "False",
                "reason": "WaitingForSlot",
                "message": "waiting for a mover slot",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            }],
        }),
    ));
    assert_eq!(attrs[0].value, Value::from("unknown"));
    assert_eq!(attrs[1].value, Value::from("unknown"));
}

#[test]
fn gated_predicate_requires_pending_and_the_repository_not_ready_reason() {
    assert!(snapshot_gated(&gated_snapshot("apps", "a", Some("daily"))));
    // A Pending Snapshot held for a DIFFERENT reason (e.g. preflight) is not gated.
    let preflight = snapshot_cr(
        "apps",
        "b",
        None,
        serde_json::json!({
            "phase": "Pending",
            "conditions": [{
                "type": "Ready",
                "status": "False",
                "reason": "PreflightFailed",
                "message": "check failed",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            }],
        }),
    );
    assert!(!snapshot_gated(&preflight));
    // A Running Snapshot with a stale RepositoryNotReady condition is not gated:
    // the phase gate keeps a launched backup out of the parked count.
    let mut launched = gated_snapshot("apps", "c", None);
    launched.status.as_mut().unwrap().phase = Some(SnapshotPhase::Running);
    assert!(!snapshot_gated(&launched));
    // No status at all: nothing to read, not gated.
    let mut bare = gated_snapshot("apps", "d", None);
    bare.status = None;
    assert!(!snapshot_gated(&bare));
}

#[test]
fn gated_gauge_counts_per_policy_and_omits_the_policy_label_when_unset() {
    let m = Metrics::new();
    let g1 = gated_snapshot("apps", "g1", Some("daily"));
    let g2 = gated_snapshot("apps", "g2", Some("daily"));
    let adhoc = gated_snapshot("apps", "adhoc", None);
    let (reader, mut writer) = reflector::store::<Snapshot>();
    for cr in [&g1, &g2, &adhoc] {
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
        series_value(&text, "kopiur_snapshot_gated", &["policy=\"daily\""]).as_deref(),
        Some("2"),
        "{text}"
    );
    // The policy-less parked Snapshot lands in a series WITHOUT a policy label.
    let no_policy_line = text
        .lines()
        .find(|l| {
            l.starts_with("kopiur_snapshot_gated{")
                && l.contains("namespace=\"apps\"")
                && !l.contains("policy=")
        })
        .unwrap_or_else(|| panic!("missing policy-less gated series: {text}"));
    assert!(
        !no_policy_line.trim_end().ends_with(" 2"),
        "{no_policy_line}"
    );
    assert!(
        no_policy_line.trim_end().ends_with(" 1"),
        "{no_policy_line}"
    );

    // Recovery: the repository came back and one parked Snapshot launched —
    // its updated (Running) copy leaves the gated population, and once every
    // parked CR is gone the series disappears entirely.
    let mut launched = g1.clone();
    launched.status.as_mut().unwrap().phase = Some(SnapshotPhase::Running);
    writer.apply_watcher_event(&watcher::Event::Apply(launched));
    let text = String::from_utf8(m.gather()).unwrap();
    assert_eq!(
        series_value(&text, "kopiur_snapshot_gated", &["policy=\"daily\""]).as_deref(),
        Some("1"),
        "{text}"
    );
    let mut launched2 = g2.clone();
    launched2.status.as_mut().unwrap().phase = Some(SnapshotPhase::Running);
    writer.apply_watcher_event(&watcher::Event::Apply(launched2));
    writer.apply_watcher_event(&watcher::Event::Delete(adhoc));
    let text = String::from_utf8(m.gather()).unwrap();
    assert!(
        !text
            .lines()
            .any(|l| l.starts_with("kopiur_snapshot_gated{")),
        "gated series must all disappear on recovery: {text}"
    );
}
