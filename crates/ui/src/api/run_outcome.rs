//! Projecting run outcomes onto the wire (issue #871): the effective
//! readiness mode, `LastRunSucceeded`, maintenance verdicts and a policy's
//! GitOps manual trigger.
//!
//! Every read goes through `kopiur_ops::run_outcome`, the same functions
//! `kubectl kopiur status` and `doctor` use, so the console and the CLI cannot
//! disagree about whether the last run worked or whether a trigger is in
//! force.

use kopiur_api::SnapshotPolicy;
use kopiur_api::common::{ReadinessMode, RunVerdict};
use kopiur_api::snapshot_policy::TriggerPhase;
use kopiur_ops::run_outcome::in_force_trigger;
use kopiur_ui_model::views::{ReadinessModeView, RunVerdictView, TriggerPhaseView, TriggerView};

pub use kopiur_ops::run_outcome::{last_run_failure, last_run_succeeded};

/// **Pure.** The effective readiness mode onto the wire. Exhaustive.
pub fn readiness_mode_view(mode: ReadinessMode) -> ReadinessModeView {
    match mode {
        ReadinessMode::Reconciled => ReadinessModeView::Reconciled,
        ReadinessMode::RunOutcome => ReadinessModeView::RunOutcome,
    }
}

/// **Pure.** A completed run's verdict onto the wire. Exhaustive; `Unknown`
/// carries the operator's string verbatim.
pub fn run_verdict_view(v: &RunVerdict) -> RunVerdictView {
    match v {
        RunVerdict::Succeeded => RunVerdictView::Succeeded,
        RunVerdict::Failed => RunVerdictView::Failed,
        RunVerdict::Unknown(raw) => RunVerdictView::Unknown { raw: raw.clone() },
    }
}

/// **Pure.** A trigger run's phase onto the wire. Exhaustive.
pub fn trigger_phase_view(p: &TriggerPhase) -> TriggerPhaseView {
    match p {
        TriggerPhase::Pending => TriggerPhaseView::Pending,
        TriggerPhase::Running => TriggerPhaseView::Running,
        TriggerPhase::Succeeded => TriggerPhaseView::Succeeded,
        TriggerPhase::Failed => TriggerPhaseView::Failed,
        TriggerPhase::Unknown(raw) => TriggerPhaseView::Unknown { raw: raw.clone() },
    }
}

/// **Pure.** A policy's manual trigger: the token its spec asks for beside the
/// run recorded for the newest token the controller observed. `None` when the
/// policy has neither — it has never used a trigger.
pub fn trigger_view(policy: &SnapshotPolicy) -> Option<TriggerView> {
    let requested = policy.spec.trigger.as_ref().and_then(|t| t.manual.clone());
    let recorded = policy.status.as_ref().and_then(|s| s.trigger.as_ref());
    if requested.is_none() && recorded.is_none() {
        return None;
    }
    Some(TriggerView {
        requested,
        observed: recorded.and_then(|t| t.manual.clone()),
        in_force: in_force_trigger(policy).is_some(),
        phase: recorded
            .and_then(|t| t.phase.as_ref())
            .map(trigger_phase_view),
        reason: recorded.and_then(|t| t.reason.clone()),
        snapshots: recorded.map(|t| t.snapshots.clone()).unwrap_or_default(),
        requested_at: recorded.and_then(|t| t.requested_at.clone()),
        completed_at: recorded.and_then(|t| t.completed_at.clone()),
    })
}

#[cfg(test)]
mod tests;
