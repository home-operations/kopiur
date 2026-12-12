//! #871: a FAILED requested run keeps the replication `Stalled` once it is
//! answered, instead of the idle arm reverting it to `Ready/Idle` on the next
//! reconcile — until a later successful run (which advances `lastReplicated`).

use super::*;
use crate::io::ReadyOutcome;

const FAILED_AT: &str = "2026-06-11T12:05:00+00:00";

fn answered(
    phase: ReplicationManualRunPhase,
    completed_at: Option<&str>,
) -> ReplicationManualRunStatus {
    ReplicationManualRunStatus {
        requested_at: Some(RAW.to_string()),
        phase: Some(phase),
        completed_at: completed_at.map(str::to_string),
    }
}

#[test]
fn failed_manual_keeps_stalled_after_answer() {
    let manual = answered(ReplicationManualRunPhase::Failed, Some(FAILED_AT));
    // No success ever recorded.
    let r = idle_ready(Some(&manual), None);
    assert_eq!(r.outcome, ReadyOutcome::Stalled);
    assert_eq!(r.reason, "ReplicationFailed");
    // what / why / fix: names the request and how to clear it.
    assert!(r.message.contains(RAW), "{}", r.message);
    assert!(
        r.message.contains("kubectl kopiur replication run"),
        "{}",
        r.message
    );
    assert!(r.message.contains("later successful run"), "{}", r.message);

    // A success OLDER than the failure does not clear it either.
    let r = idle_ready(Some(&manual), Some("2026-06-11T11:00:00+00:00"));
    assert_eq!(r.outcome, ReadyOutcome::Stalled);
    assert_eq!(r.reason, "ReplicationFailed");

    // Deterministic: the guard in `patch_ready_if_changed` sees the same
    // (status, reason) every pass, so it never flaps.
    assert_eq!(
        idle_ready(Some(&manual), None),
        idle_ready(Some(&manual), None)
    );

    // The idle arm folds it in when there is no fresh stall this pass.
    let r = idle_report(None, Some(&manual), None);
    assert_eq!(r.reason, "ReplicationFailed");
}

#[test]
fn later_scheduled_success_clears() {
    let manual = answered(ReplicationManualRunPhase::Failed, Some(FAILED_AT));
    let r = idle_ready(Some(&manual), Some("2026-06-11T13:00:00+00:00"));
    assert_eq!(r.outcome, ReadyOutcome::Ready);
    assert_eq!(r.reason, "Idle");
}

#[test]
fn succeeded_manual_is_idle() {
    let manual = answered(ReplicationManualRunPhase::Succeeded, Some(FAILED_AT));
    let r = idle_ready(Some(&manual), Some(FAILED_AT));
    assert_eq!(r.outcome, ReadyOutcome::Ready);
    assert_eq!(r.reason, "Idle");
    // Nothing recorded at all: plain idle.
    assert_eq!(idle_ready(None, None).reason, "Idle");
    // In-flight / pending phases are not a failure.
    for phase in [
        ReplicationManualRunPhase::Pending,
        ReplicationManualRunPhase::Running,
    ] {
        assert_eq!(
            idle_ready(Some(&answered(phase, None)), None).reason,
            "Idle"
        );
    }
}

#[test]
fn failed_without_completed_at_only_sticks_when_nothing_ever_succeeded() {
    // Legacy status with no completion instant: with a success on record we
    // cannot prove the failure is newer, so never wedge Stalled forever.
    let manual = answered(ReplicationManualRunPhase::Failed, None);
    assert_eq!(idle_ready(Some(&manual), Some(FAILED_AT)).reason, "Idle");
    assert_eq!(idle_ready(Some(&manual), None).reason, "ReplicationFailed");
}

#[test]
fn a_fresh_stall_still_wins_over_the_recorded_outcome() {
    let manual = answered(ReplicationManualRunPhase::Failed, Some(FAILED_AT));
    let stall = RunStall::new("InvalidRunRequest", "bad annotation");
    let r = idle_report(Some(&stall), Some(&manual), None);
    assert_eq!(r.outcome, ReadyOutcome::Stalled);
    assert_eq!(r.reason, "InvalidRunRequest");
    assert_eq!(r.message, "bad annotation");
}

#[test]
fn the_controller_fallback_message_is_one_text() {
    // The controller's text is only a FALLBACK: normally the mover already
    // wrote Ready=False/ReplicationFailed with the real kopia error, and the
    // (status, reason)-guarded write keeps it. The controller's text lands only
    // when the mover could not write status (crash / OOM) or after
    // ManualRunOutcomeLost — and then the in-pass stall and the later idle
    // passes must say the same thing.
    let manual = answered(ReplicationManualRunPhase::Failed, Some(FAILED_AT));
    assert_eq!(
        idle_ready(Some(&manual), None).message,
        failed_manual_run_message(RAW)
    );
}

#[test]
fn lost_outcome_of_a_run_that_actually_succeeded_is_idle() {
    // ManualRunOutcomeLost: the Job was TTL-reaped before its outcome was
    // read, so the controller recorded Failed with completedAt = now. But the
    // run SUCCEEDED — the mover stamped lastReplicated after the request and
    // before that `now`. A genuine failure never stamps lastReplicated, so
    // this must not stick as a false "failed".
    let manual = answered(
        ReplicationManualRunPhase::Failed,
        Some("2026-06-11T14:00:00+00:00"),
    );
    let r = idle_ready(Some(&manual), Some("2026-06-11T12:03:00+00:00"));
    assert_eq!(r.outcome, ReadyOutcome::Ready);
    assert_eq!(r.reason, "Idle");
    // A success BEFORE the request still does not clear a real failure.
    let r = idle_ready(Some(&manual), Some("2026-06-11T11:59:00+00:00"));
    assert_eq!(r.reason, "ReplicationFailed");
}
