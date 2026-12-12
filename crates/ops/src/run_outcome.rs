//! Run outcomes as every surface reads them: the `LastRunSucceeded`
//! condition a `SnapshotSchedule`, `SnapshotPolicy` or `Maintenance` carries,
//! and whether a policy's recorded manual trigger is still the one its spec
//! asks for.
//!
//! The controller writes these (issue #871); this module only reads them, so
//! `kubectl kopiur status`, `kubectl kopiur doctor` and the web console answer
//! "did the last run work?" with one definition.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::SnapshotPolicy;
use kopiur_api::snapshot_policy::TriggerStatus;

/// The words a failed run's report carries when the operator wrote no
/// message on the condition: still says it failed, and where to look.
pub const NO_FAILURE_MESSAGE: &str = "(no condition message; kubectl describe it)";

fn last_run_condition(conditions: &[Condition]) -> Option<&Condition> {
    conditions
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::LAST_RUN_SUCCEEDED_CONDITION)
}

/// **Pure.** The `LastRunSucceeded` condition as a tri-state: `Some(true)`
/// when the latest completed run succeeded, `Some(false)` when it failed, and
/// `None` while no run has completed (`Unknown`) or the condition is absent —
/// an operator older than #871 never writes it.
pub fn last_run_succeeded(conditions: &[Condition]) -> Option<bool> {
    match last_run_condition(conditions)?.status.as_str() {
        "True" => Some(true),
        "False" => Some(false),
        _ => None,
    }
}

/// **Pure.** When the latest run started failing: the `lastTransitionTime` of
/// a `LastRunSucceeded=False` condition. `None` unless it is `False`. Under
/// the default `readiness.mode: Reconciled` a failed run never touches `Ready`,
/// so this — not the `Ready`/`Stalled` transition — is the instant a failed run
/// is dated by.
pub fn last_run_failed_at(conditions: &[Condition]) -> Option<chrono::DateTime<chrono::Utc>> {
    let c = last_run_condition(conditions).filter(|c| c.status == "False")?;
    crate::snapshots::meta_time(&c.last_transition_time)
}

/// **Pure.** The `LastRunSucceeded` message while the latest run failed — the
/// operator's own account of which runs failed. `None` unless the condition is
/// `False`; an empty message becomes [`NO_FAILURE_MESSAGE`] so a failure is
/// never rendered as a blank.
pub fn last_run_failure(conditions: &[Condition]) -> Option<String> {
    let c = last_run_condition(conditions).filter(|c| c.status == "False")?;
    Some(if c.message.is_empty() {
        NO_FAILURE_MESSAGE.to_string()
    } else {
        c.message.clone()
    })
}

/// **Pure.** The policy's recorded trigger run (`status.trigger`), but only
/// while `spec.trigger.manual` still carries the same token.
///
/// That is the run the controller's readiness fold answers for: removing the
/// token leaves the record as history with no gating effect, and a changed
/// token supersedes it before the controller has even observed the new one. A
/// surface that flags a `Failed` trigger must therefore flag only this one, or
/// it reports a retried — or abandoned — request forever.
pub fn in_force_trigger(policy: &SnapshotPolicy) -> Option<&TriggerStatus> {
    let requested = policy.spec.trigger.as_ref()?.manual.as_deref()?;
    policy
        .status
        .as_ref()?
        .trigger
        .as_ref()
        .filter(|t| t.manual.as_deref() == Some(requested))
}

#[cfg(test)]
mod tests;
