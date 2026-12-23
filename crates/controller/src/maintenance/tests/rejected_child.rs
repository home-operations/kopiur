//! #887 re-review: a `Maintenance` that is `Stalled` for a reason of its OWN
//! (its runs are yielding the lease, or `readiness.mode: RunOutcome` is past
//! its failure threshold) and whose next Job the apiserver rejects.
//!
//! Two writers then want the one `Stalled` condition in the same pass: the
//! reconciler writes its verdict BEFORE the spawn, and the rejection wrapper
//! writes `ChildRejected` after it. If each overwrote the other, every pass
//! would be two status writes, and each write is a watch event that starts
//! the next pass at once: a hot loop of writes and Job applies with no
//! backoff. The reconciler's own verdict must win, so the passes converge.

use super::yield_outcome::failing_maint;
use super::*;

use kopiur_api::maintenance::LEASE_HELD_BY_OTHER_REASON;

fn rejected_job() -> crate::error::Error {
    crate::io::child_apply_error(
        "Job",
        "apps",
        "nas-primary-quick-1",
        kopiur_testkit::invalid_error("ValidatingAdmissionPolicy 'no-jobs' denied request", &[]),
    )
}

/// Run `passes` reconcile passes of `maint` as its two condition writers see
/// them, against one evolving status: the reconciler's pre-spawn `Ready` set
/// (`maintenance_ready_conditions`), then the rejection wrapper's write for a
/// spawn answered 422. Returns how many of those were real writes per pass.
fn condition_writes_per_pass(mut maint: Maintenance, passes: usize) -> Vec<usize> {
    let generation = maint.metadata.generation;
    let err = rejected_job();
    let (rejected, message) =
        crate::io::child_rejected_message("Maintenance", &err).expect("a rejection");
    (0..passes)
        .map(|_| {
            let mut writes = 0;
            if let Some(conditions) = maintenance_ready_conditions(&maint) {
                maint.status.get_or_insert_with(Default::default).conditions = conditions;
                writes += 1;
            }
            let live = maint.status.as_ref().map(|s| s.conditions.clone());
            if let Some(conditions) = crate::io::child_rejected_conditions(
                &live.unwrap_or_default(),
                rejected.reason(),
                &message,
                generation,
            ) {
                maint.status.get_or_insert_with(Default::default).conditions = conditions;
                writes += 1;
            }
            writes
        })
        .collect()
}

fn stalled_reason(maint: &Maintenance) -> Option<String> {
    maintenance_ready_conditions(maint)
        .unwrap_or_else(|| maint.status.clone().unwrap_or_default().conditions)
        .into_iter()
        .find(|c| c.type_ == crate::consts::STALLED_CONDITION && c.status == "True")
        .map(|c| c.reason)
}

/// Yielding the lease is the reconciler's own `Stalled` verdict.
#[test]
fn a_yielding_maintenance_with_a_rejected_job_settles_after_one_write() {
    let maint = failing_maint("False", LEASE_HELD_BY_OTHER_REASON);
    assert!(
        stalled_reason(&maint).is_some(),
        "the fixture is Stalled on its own"
    );
    let writes = condition_writes_per_pass(maint, 3);
    assert_eq!(
        writes,
        [1, 0, 0],
        "one write records the verdict; after that the two writers agree"
    );
}

/// So is a failure streak under `readiness.mode: RunOutcome`.
#[test]
fn a_run_outcome_stalled_maintenance_with_a_rejected_job_settles_after_one_write() {
    let mut maint = failing_maint("True", "LeaseOwned");
    maint.spec.readiness = Some(
        serde_json::from_value(serde_json::json!({ "mode": "RunOutcome", "failureThreshold": 1 }))
            .expect("readiness"),
    );
    assert_eq!(
        stalled_reason(&maint).as_deref(),
        Some("LastRunFailed"),
        "the fixture is Stalled by its failure streak"
    );
    let writes = condition_writes_per_pass(maint, 3);
    assert_eq!(writes, [1, 0, 0]);
}

/// A Maintenance that is NOT stalled on its own still gets the rejection
/// surfaced, once, and then settles (the reconciler's `Ready` write leaves
/// the standing rejection alone).
#[test]
fn a_healthy_maintenance_with_a_rejected_job_surfaces_it_once() {
    let mut maint = failing_maint("True", "LeaseOwned");
    maint.status.as_mut().expect("status").quick = None;
    assert_eq!(stalled_reason(&maint), None);
    let writes = condition_writes_per_pass(maint.clone(), 3);
    assert_eq!(writes[1..], [0, 0], "no writes once surfaced: {writes:?}");
    assert!(writes[0] >= 1, "{writes:?}");
}
