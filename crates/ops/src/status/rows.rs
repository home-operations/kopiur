//! The policy, schedule and maintenance rows: each object's own fields plus
//! the run outcome the controller recorded for it (issue #871).

use kopiur_api::common::{PhaseLabel, RunVerdict, repo_key};
use kopiur_api::maintenance::RunStatus;
use kopiur_api::{Maintenance, SnapshotPolicy, SnapshotSchedule};
use kube::ResourceExt;

use super::build::policy_repository_display;
use super::{MaintenanceRow, PolicyRow, ScheduleRow};
use crate::run_outcome::{in_force_trigger, last_run_failure, last_run_succeeded};

/// Build the policy row. Pure.
pub(super) fn policy_row(policy: &SnapshotPolicy) -> PolicyRow {
    let status = policy.status.as_ref();
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    let trigger = status.and_then(|s| s.trigger.as_ref());
    PolicyRow {
        name: policy.name_any(),
        namespace: policy.metadata.namespace.clone().unwrap_or_default(),
        repository: policy_repository_display(
            &policy.spec,
            policy.metadata.namespace.as_deref().unwrap_or_default(),
        ),
        suspended: policy.spec.suspend,
        last_snapshot: status.and_then(|s| s.last_successful_snapshot.clone()),
        last_verified: status.and_then(|s| s.last_verified.clone()),
        last_run_succeeded: last_run_succeeded(conditions),
        last_run_problem: last_run_failure(conditions),
        trigger_token: trigger.and_then(|t| t.manual.clone()),
        trigger_phase: trigger
            .and_then(|t| t.phase.as_ref())
            .map(|p| p.label().to_string()),
        trigger_in_force: trigger.map(|_| in_force_trigger(policy).is_some()),
    }
}

/// Build the schedule row. Pure. `policy` is the already-rendered policy
/// column (a name, or `(selector)`).
pub(super) fn schedule_row(schedule: &SnapshotSchedule, policy: String) -> ScheduleRow {
    let status = schedule.status.as_ref();
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    ScheduleRow {
        name: schedule.name_any(),
        namespace: schedule.metadata.namespace.clone().unwrap_or_default(),
        policy,
        cron: schedule.spec.schedule.cron.clone(),
        suspended: schedule.spec.schedule.suspend,
        last_fire: status
            .and_then(|s| s.last_schedule.as_ref())
            .and_then(|l| l.at.clone()),
        next_fire: status
            .and_then(|s| s.next_schedule.as_ref())
            .and_then(|n| n.at.clone()),
        // The controller's per-slot fold writes the streak (#871); it is no
        // longer a hard-coded zero, so a non-zero value is a real streak.
        consecutive_failures: status
            .and_then(|s| s.consecutive_failures)
            .filter(|&n| n > 0),
        last_run_succeeded: last_run_succeeded(conditions),
        last_run_problem: last_run_failure(conditions),
    }
}

/// One track's latest verdict as its label. Pure.
fn outcome_label(run: Option<&RunStatus>) -> Option<String> {
    run.and_then(|r| r.last_outcome.as_ref())
        .map(|v: &RunVerdict| v.label().to_string())
}

/// One track's failure streak when non-zero. Pure.
fn streak(run: Option<&RunStatus>) -> Option<i64> {
    run.and_then(|r| r.consecutive_failures).filter(|&n| n > 0)
}

/// Build the maintenance row. Pure.
pub(super) fn maintenance_row(m: &Maintenance) -> MaintenanceRow {
    let namespace = m.metadata.namespace.clone().unwrap_or_default();
    let status = m.status.as_ref();
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    let quick = status.and_then(|s| s.quick.as_ref());
    let full = status.and_then(|s| s.full.as_ref());
    MaintenanceRow {
        name: m.name_any(),
        repository: repo_key(&m.spec.repository, &namespace),
        namespace,
        quick_last_outcome: outcome_label(quick),
        quick_consecutive_failures: streak(quick),
        full_last_outcome: outcome_label(full),
        full_consecutive_failures: streak(full),
        last_run_succeeded: last_run_succeeded(conditions),
        last_run_problem: last_run_failure(conditions),
    }
}
