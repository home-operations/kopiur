//! #871: the schedule's opt-in `RunOutcome` readiness and the always-written
//! `LastRunSucceeded` condition (`schedule_ready_status`), plus the wait
//! path's outcome-changed patch trigger.

use super::*;
use crate::run_outcome::RunHealth;
use kopiur_api::common::{ReadinessMode, ReadinessSpec, RunVerdict};
use kopiur_api::consts::{LAST_RUN_FAILED_READY_REASON, LAST_RUN_SUCCEEDED_CONDITION};
use kopiur_api::snapshot_schedule::SnapshotScheduleStatus;

const SCHED: &str = "nightly";

fn failed_health() -> RunHealth {
    RunHealth {
        verdict: Some(RunVerdict::Failed),
        streak: 1,
        detail: "Snapshot nightly-20261201020000 failed".into(),
    }
}

fn cond<'a>(conds: &'a serde_json::Value, type_: &str) -> &'a serde_json::Value {
    conds
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == type_)
        .unwrap_or_else(|| panic!("no {type_} condition in {conds}"))
}

#[test]
fn ready_status_run_outcome_stalls_on_failed_slot() {
    let sched = schedule_fixture("apps", SCHED, ConcurrencyPolicy::Forbid);
    let readiness = ReadinessSpec {
        mode: ReadinessMode::RunOutcome,
        failure_threshold: 1,
    };
    let (conds, _) = schedule_ready_status(&sched, None, None, None, &failed_health(), readiness);
    assert_eq!(cond(&conds, "Ready")["status"], "False");
    assert_eq!(
        cond(&conds, "Ready")["reason"],
        LAST_RUN_FAILED_READY_REASON
    );
    assert_eq!(
        cond(&conds, LAST_RUN_SUCCEEDED_CONDITION)["status"],
        "False"
    );
}

#[test]
fn ready_status_reconciled_mode_stays_ready_on_failed_slot() {
    let sched = schedule_fixture("apps", SCHED, ConcurrencyPolicy::Forbid);
    let (conds, _) = schedule_ready_status(
        &sched,
        None,
        None,
        None,
        &failed_health(),
        ReadinessSpec::default(),
    );
    assert_eq!(cond(&conds, "Ready")["status"], "True");
    assert_eq!(cond(&conds, "Ready")["reason"], "Scheduled");
    assert_eq!(
        cond(&conds, LAST_RUN_SUCCEEDED_CONDITION)["status"],
        "False"
    );
}

#[test]
fn wait_path_patches_when_outcome_changed() {
    let mut sched = schedule_fixture("apps", SCHED, ConcurrencyPolicy::Forbid);
    sched.metadata.generation = Some(1);
    sched.status = Some(SnapshotScheduleStatus {
        observed_generation: Some(1),
        ..Default::default()
    });
    let resolved = resolved("UTC");
    assert!(!wait_needs_status_patch(
        &sched,
        &resolved,
        WaitFacts::default()
    ));
    let changed = WaitFacts {
        outcome_changed: true,
        ..Default::default()
    };
    assert!(wait_needs_status_patch(&sched, &resolved, changed));
}

/// Controller ruling: suspend wins over a `RunOutcome` gate, while
/// `LastRunSucceeded` still reports the failure.
#[test]
fn suspended_run_outcome_schedule_is_ready_with_failed_last_run() {
    let mut sched = schedule_fixture("apps", SCHED, ConcurrencyPolicy::Forbid);
    sched.spec.schedule.suspend = true;
    let readiness = ReadinessSpec {
        mode: ReadinessMode::RunOutcome,
        failure_threshold: 1,
    };
    let (conds, _) = schedule_ready_status(&sched, None, None, None, &failed_health(), readiness);
    assert_eq!(cond(&conds, "Ready")["status"], "True");
    assert_eq!(cond(&conds, "Ready")["reason"], "Suspended");
    assert_eq!(
        cond(&conds, LAST_RUN_SUCCEEDED_CONDITION)["status"],
        "False"
    );
}
