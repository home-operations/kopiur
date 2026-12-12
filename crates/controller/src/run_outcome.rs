//! The shared run-outcome readiness fold (#871): how a schedule / policy /
//! maintenance / replication object's **latest completed run** and its
//! **manual trigger** feed the standard kstatus `Ready` condition, plus the
//! always-written `LastRunSucceeded` condition.
//!
//! Every run-producing reconciler calls the same two pure functions so the
//! semantics cannot drift between kinds:
//!
//! - [`last_run_condition`] writes `LastRunSucceeded` with BOTH polarities (and
//!   `Unknown` before any run completes), whatever `spec.readiness.mode` says.
//! - [`fold_readiness`] decides whether `readiness.mode: RunOutcome` overrides
//!   the `Ready` the caller was about to write. It is consulted ONLY where the
//!   caller would otherwise write `Ready`: structural holds (repository not
//!   ready, suspended, invalid spec, …) keep their precedence and never reach it.
//!
//! Both are pure — no client, no clock beyond the condition timestamp — so the
//! whole truth table is unit-tested in `run_outcome/tests.rs`.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{ReadinessMode, RunVerdict};
use kopiur_api::consts::{
    LAST_RUN_FAILED_READY_REASON, LAST_RUN_SUCCEEDED_CONDITION, NO_COMPLETED_RUN_REASON,
    RUN_FAILED_REASON, RUN_SUCCEEDED_REASON, TRIGGERED_RUN_FAILED_REASON,
    TRIGGERED_RUN_IN_PROGRESS_REASON,
};

use crate::io;

/// Re-exported from [`kopiur_api::consts`], where the CLI and console can see
/// it too.
pub use kopiur_api::consts::UNRECOGNIZED_VERDICT_REASON;

/// `names` joined with `", "`, at most
/// [`MAX_RECORDED_FAILED_SNAPSHOTS`](kopiur_api::snapshot_schedule::MAX_RECORDED_FAILED_SNAPSHOTS)
/// of them, then `", and N more"` for the rest of `total` (the full count,
/// which may exceed `names.len()` when the caller only kept the first few).
/// The ONE capping rule every run-outcome message uses, so a large fan-out can
/// never bloat a condition message and the wording cannot drift between kinds.
pub fn cap_names(names: &[&str], total: usize) -> String {
    let cap = kopiur_api::snapshot_schedule::MAX_RECORDED_FAILED_SNAPSHOTS;
    let shown = &names[..names.len().min(cap)];
    let more = total.saturating_sub(shown.len());
    let mut out = shown.join(", ");
    if more > 0 {
        out.push_str(&format!(", and {more} more"));
    }
    out
}

/// `detail`, or a pointer at the object's status when it is empty — so a
/// message never renders as `failed: .`.
fn or_see_status(detail: &str) -> &str {
    match detail.trim().is_empty() {
        true => "see status for which runs failed",
        false => detail,
    }
}

/// What the caller knows about its latest completed run(s), already reduced
/// from its own status (per-snapshot, per-cell, per-maintenance-kind…).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunHealth {
    /// The latest completed run's verdict; `None` before any run completes.
    pub verdict: Option<RunVerdict>,
    /// How many of the most recent counted runs failed IN A ROW (0 when the
    /// latest succeeded). Compared against `readiness.failureThreshold`.
    pub streak: u32,
    /// Human detail naming what failed (snapshots / cells / kinds). The caller
    /// caps it (a handful of names plus "and N more") so a large fan-out can't
    /// bloat the condition message. Ignored when the latest run succeeded.
    pub detail: String,
}

/// The state of the `spec.trigger.manual` token's run, as the caller resolved it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriggerGate {
    /// No token, or the current token's run already succeeded.
    Clear,
    /// The current token's run is pending or in flight; the payload says which.
    InProgress(String),
    /// The current token's run failed; the payload says what failed and why.
    Failed(String),
    /// The current token's run is held because the policy matches no sources
    /// and `spec.trigger.onNoSources` is `Hold`. (Under the default `Defer` a
    /// no-sources token never holds: the caller reports [`TriggerGate::Clear`].)
    HeldNoSources,
}

/// A replacement for the `Ready` the caller would otherwise write: hand
/// `(outcome, reason, message)` straight to [`io::set_ready`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyOverride {
    /// The kstatus outcome to report instead of `Ready`.
    pub outcome: io::ReadyOutcome,
    /// The machine-readable `reason` (one of the #871 `Ready` reasons).
    pub reason: &'static str,
    /// The what/why/fix message for humans.
    pub message: String,
}

/// Fold the latest run outcome and the manual-trigger state into `Ready`.
///
/// `None` ⇒ the caller writes its usual `Ready`. Call this ONLY where the
/// caller WOULD write `Ready` — structural holds keep precedence. Under
/// [`ReadinessMode::Reconciled`] (the default) this is always `None`: run
/// outcomes are reported via `LastRunSucceeded` only.
///
/// Under [`ReadinessMode::RunOutcome`], first match wins:
/// 1. trigger [`TriggerGate::InProgress`] / [`TriggerGate::HeldNoSources`] →
///    `Reconciling` / `TriggeredRunInProgress` (a CI `kubectl wait` keeps waiting);
/// 2. trigger [`TriggerGate::Failed`] → `Stalled` / `TriggeredRunFailed`;
/// 3. verdict `Failed` with `streak >= failure_threshold` → `Stalled` / `LastRunFailed`;
/// 4. otherwise `None`.
///
/// An [`RunVerdict::Unknown`] verdict never gates: this build must not hold
/// `Ready` on a value it cannot read. A `failure_threshold` of 0 (rejected at
/// admission) is treated as 1 so a stray value can't make every object Stalled.
pub fn fold_readiness(
    mode: ReadinessMode,
    failure_threshold: u32,
    health: &RunHealth,
    trigger: &TriggerGate,
) -> Option<ReadyOverride> {
    match mode {
        ReadinessMode::Reconciled => None,
        ReadinessMode::RunOutcome => fold_run_outcome(failure_threshold.max(1), health, trigger),
    }
}

fn fold_run_outcome(
    threshold: u32,
    health: &RunHealth,
    trigger: &TriggerGate,
) -> Option<ReadyOverride> {
    match trigger {
        TriggerGate::InProgress(what) => return Some(trigger_in_progress(what)),
        TriggerGate::HeldNoSources => {
            return Some(trigger_in_progress(
                "the run for the current spec.trigger.manual token is held because the \
                 policy matches no sources (spec.trigger.onNoSources: Hold); it starts once a \
                 source matches. To let Ready through while nothing matches, use the default \
                 onNoSources Defer instead",
            ));
        }
        TriggerGate::Failed(why) => {
            let why = or_see_status(why);
            return Some(ReadyOverride {
                outcome: io::ReadyOutcome::Stalled,
                reason: TRIGGERED_RUN_FAILED_REASON,
                message: format!(
                    "The run for the current spec.trigger.manual token failed: {why}. \
                     readiness.mode RunOutcome holds Ready=False for this token; it is \
                     never retried automatically. Fix: change spec.trigger.manual to retry."
                ),
            });
        }
        TriggerGate::Clear => {}
    }
    match &health.verdict {
        Some(RunVerdict::Failed) if health.streak >= threshold => Some(ReadyOverride {
            outcome: io::ReadyOutcome::Stalled,
            reason: LAST_RUN_FAILED_READY_REASON,
            message: format!(
                "The last {streak} run(s) failed (readiness.failureThreshold is {threshold}): \
                 {detail}. readiness.mode RunOutcome holds Ready=False until a run \
                 succeeds. Fix: inspect the failed run's Job/Snapshot status for the cause \
                 and correct it; the next successful run clears this (or set \
                 spec.trigger.manual to run one now).",
                streak = health.streak,
                detail = or_see_status(&health.detail),
            ),
        }),
        Some(RunVerdict::Failed)
        | Some(RunVerdict::Succeeded)
        | Some(RunVerdict::Unknown(_))
        | None => None,
    }
}

fn trigger_in_progress(what: &str) -> ReadyOverride {
    ReadyOverride {
        outcome: io::ReadyOutcome::Reconciling,
        reason: TRIGGERED_RUN_IN_PROGRESS_REASON,
        message: format!(
            "A spec.trigger.manual run has not finished: {what}. readiness.mode RunOutcome \
             reports Ready=False until it completes. No action needed unless it stays \
             here; then check the run's Job and the repository's readiness."
        ),
    }
}

/// Upsert `LastRunSucceeded` onto `existing` from `health`, with both
/// polarities so it self-clears: `True`/`RunSucceeded`, `False`/`RunFailed`
/// (message carries `detail`), `Unknown`/`NoCompletedRun` before any run, and
/// `Unknown`/[`UNRECOGNIZED_VERDICT_REASON`] for a verdict this build can't
/// read. Order-stable and transition-time-preserving via
/// [`io::upsert_condition_status`].
pub fn last_run_condition(
    existing: &[Condition],
    generation: Option<i64>,
    health: &RunHealth,
) -> Vec<Condition> {
    let (status, reason, message) = match &health.verdict {
        None => (
            "Unknown",
            NO_COMPLETED_RUN_REASON,
            "No run has completed yet, so there is no outcome to report. It is written \
             when the first run finishes."
                .to_string(),
        ),
        Some(RunVerdict::Succeeded) => (
            "True",
            RUN_SUCCEEDED_REASON,
            "The latest completed run succeeded.".to_string(),
        ),
        Some(RunVerdict::Failed) => (
            "False",
            RUN_FAILED_REASON,
            format!(
                "The latest completed run failed ({streak} in a row): {detail}. Fix: \
                 inspect the failed run's Job/Snapshot status for the cause and correct \
                 it; the next successful run sets this True.",
                streak = health.streak,
                detail = or_see_status(&health.detail),
            ),
        ),
        Some(RunVerdict::Unknown(raw)) => (
            "Unknown",
            UNRECOGNIZED_VERDICT_REASON,
            format!(
                "The latest run's recorded verdict {raw:?} is not one this operator build \
                 recognizes (written by a newer kopiur?), so its outcome can't be told. \
                 Fix: run a matching or newer kopiur controller."
            ),
        ),
    };
    io::upsert_condition_status(
        existing,
        LAST_RUN_SUCCEEDED_CONDITION,
        status,
        reason,
        &message,
        generation,
    )
}

#[cfg(test)]
mod tests;
