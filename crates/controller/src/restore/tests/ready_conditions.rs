use super::*;

// --- kstatus Ready conditions (ADR-0005 §2) -----------------------------
// Regression: the job-terminal transitions used to write the phase ALONE
// (no conditions), so `kubectl wait --for=condition=Ready` and Flux
// healthChecks could never gate on a Completed Restore; and the
// missing-snapshot/awaiting-claim patches replaced the whole conditions
// array, dropping domain conditions set earlier.

#[test]
fn ready_outcome_maps_every_phase() {
    use crate::io::ReadyOutcome;
    assert_eq!(
        restore_ready_outcome(&RestorePhase::Completed),
        ReadyOutcome::Ready
    );
    assert_eq!(
        restore_ready_outcome(&RestorePhase::Failed),
        ReadyOutcome::Stalled
    );
    for p in [
        RestorePhase::Pending,
        RestorePhase::Resolving,
        RestorePhase::Restoring,
        // Never Ready, never Stalled — `kubectl wait` keeps waiting.
        RestorePhase::Unknown("Staging".into()),
    ] {
        assert_eq!(
            restore_ready_outcome(&p),
            ReadyOutcome::Reconciling,
            "{p:?}"
        );
    }
}

fn cond<'a>(v: &'a serde_json::Value, type_: &str) -> &'a serde_json::Value {
    v["conditions"]
        .as_array()
        .expect("conditions array")
        .iter()
        .find(|c| c["type"] == type_)
        .unwrap_or_else(|| panic!("missing condition {type_}"))
}

#[test]
fn ready_status_completed_sets_ready_and_preserves_domain_conditions() {
    let r = restore_with_condition("Resolved", "True");
    let v = restore_ready_status(&r, RestorePhase::Completed, "RestoreSucceeded", "done");
    assert_eq!(v["phase"], "Completed");
    assert_eq!(v["observedGeneration"], 3);
    assert_eq!(cond(&v, "Ready")["status"], "True");
    assert_eq!(cond(&v, "Ready")["reason"], "RestoreSucceeded");
    assert_eq!(cond(&v, "Reconciling")["status"], "False");
    assert_eq!(cond(&v, "Stalled")["status"], "False");
    // The pre-existing domain condition survives the phase write (the old
    // bare-array patches dropped it).
    assert_eq!(cond(&v, "Resolved")["status"], "True");
}

#[test]
fn ready_status_failed_is_stalled_not_ready() {
    let r = restore_with_condition("MoverPermitted", "True");
    let v = restore_ready_status(
        &r,
        RestorePhase::Failed,
        "MoverJobFailed",
        "the restore mover Job failed",
    );
    assert_eq!(v["phase"], "Failed");
    assert_eq!(cond(&v, "Ready")["status"], "False");
    assert_eq!(cond(&v, "Stalled")["status"], "True");
    assert_eq!(cond(&v, "Stalled")["reason"], "MoverJobFailed");
    assert_eq!(cond(&v, "MoverPermitted")["status"], "True");
}

/// The mover-stamp race the e2e caught live: the mover PATCHes
/// `phase: Completed` (no conditions) before the controller's Job-terminal
/// transition runs, so the object sits terminal with the in-flight trio
/// (`Ready=False reason=MoverJobCreated`). The terminal gate must detect
/// that as NOT settled and heal; once healed it must read as settled (the
/// self-gate that stops re-patching).
#[test]
fn mover_stamped_terminal_phase_without_ready_is_not_settled() {
    let mut r = restore_with_condition("Resolved", "True");
    // In-flight trio, as written by the MoverJobCreated transition.
    let inflight = io::set_ready(
        &r.status.as_ref().unwrap().conditions,
        r.metadata.generation,
        io::ReadyOutcome::Reconciling,
        "MoverJobCreated",
        "created the restore mover Job",
    );
    let mut status = r.status.take().unwrap();
    status.conditions = inflight;
    status.phase = Some(RestorePhase::Completed); // mover stamp: phase only
    r.status = Some(status);

    assert!(!kstatus_settled_for(&r, &RestorePhase::Completed));
    assert!(!kstatus_settled_for(&r, &RestorePhase::Failed));

    // Heal (what the terminal gate patches), then it must be settled.
    let healed = restore_ready_status(&r, RestorePhase::Completed, "RestoreSucceeded", "done");
    let mut status = r.status.take().unwrap();
    status.conditions = serde_json::from_value(healed["conditions"].clone()).unwrap();
    r.status = Some(status);
    assert!(kstatus_settled_for(&r, &RestorePhase::Completed));
    // ...and the domain condition still survives the heal.
    let conds = &r.status.as_ref().unwrap().conditions;
    assert!(
        conds
            .iter()
            .any(|c| c.type_ == "Resolved" && c.status == "True")
    );
}

#[test]
fn ready_status_in_flight_is_reconciling() {
    let r = restore_with_condition("Resolved", "True");
    let v = restore_ready_status(
        &r,
        RestorePhase::Restoring,
        "MoverJobRunning",
        "the restore mover Job is in flight",
    );
    assert_eq!(v["phase"], "Restoring");
    assert_eq!(cond(&v, "Ready")["status"], "False");
    assert_eq!(cond(&v, "Reconciling")["status"], "True");
    assert_eq!(cond(&v, "Reconciling")["reason"], "MoverJobRunning");
    assert_eq!(cond(&v, "Stalled")["status"], "False");
}

#[test]
fn pvc_claims_restore_matches_only_our_datasourceref() {
    let claim = pvc(serde_json::json!({
        "metadata": { "name": "qui", "namespace": "downloads" },
        "spec": { "dataSourceRef": {
            "apiGroup": "kopiur.home-operations.com", "kind": "Restore", "name": "qui",
        } },
    }));
    assert!(pvc_claims_restore(&claim, "qui"));
    assert!(!pvc_claims_restore(&claim, "other"));

    // Wrong apiGroup (a VolSync ReplicationDestination) must not match.
    let volsync = pvc(serde_json::json!({
        "metadata": { "name": "qui", "namespace": "downloads" },
        "spec": { "dataSourceRef": {
            "apiGroup": "volsync.backube", "kind": "ReplicationDestination", "name": "qui",
        } },
    }));
    assert!(!pvc_claims_restore(&volsync, "qui"));

    // No dataSourceRef at all.
    let plain = pvc(serde_json::json!({ "metadata": { "name": "qui" }, "spec": {} }));
    assert!(!pvc_claims_restore(&plain, "qui"));
}

#[test]
fn pvc_is_bound_reads_volume_name_or_phase() {
    assert!(pvc_is_bound(&pvc(serde_json::json!({
        "metadata": { "name": "p" }, "spec": { "volumeName": "pvc-123" },
    }))));
    assert!(pvc_is_bound(&pvc(serde_json::json!({
        "metadata": { "name": "p" }, "spec": {}, "status": { "phase": "Bound" },
    }))));
    assert!(!pvc_is_bound(&pvc(serde_json::json!({
        "metadata": { "name": "p" }, "spec": {}, "status": { "phase": "Pending" },
    }))));
}
