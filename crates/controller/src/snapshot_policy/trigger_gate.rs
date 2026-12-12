//! What the `spec.trigger.manual` token's state means for the rest of the
//! policy pass (#871): the [`TriggerGate`] the readiness fold reads, and the
//! prune hold that keeps an in-flight token's children out of retention.

use std::collections::BTreeSet;

use kube::ResourceExt;

use kopiur_api::consts::{
    FANOUT_TOO_LARGE_REASON, NO_SOURCES_MATCHED_REASON, TRIGGER_WAITING_FOR_IN_FLIGHT_REASON,
    TRIGGER_WAITING_FOR_POLICY_REASON,
};
use kopiur_api::snapshot_policy::{OnNoSources, TriggerPhase, TriggerSpec, TriggerStatus};
use kopiur_api::snapshot_schedule::MAX_RECORDED_FAILED_SNAPSHOTS;
use kopiur_api::{Snapshot, SnapshotPolicy};

use super::run_outcome::{Finished, finished};
use super::trigger::current_token;
use crate::run_outcome::TriggerGate;
use crate::snapshot_schedule::FANOUT_CAP;

/// **Pure.** The gate the current token puts on `Ready` (under
/// `readiness.mode: RunOutcome`; the fold ignores it otherwise).
///
/// `status` is this pass's `status.trigger` (the plan's, else the recorded
/// one); a status for a different token reads as "not observed yet". No token
/// ⇒ [`TriggerGate::Clear`], so removing `spec.trigger.manual` drops the hold,
/// a failed one included. `Pending` because nothing matches
/// ([`NO_SOURCES_MATCHED_REASON`]) is `Clear` under `onNoSources: Defer` and
/// [`TriggerGate::HeldNoSources`] under `Hold`; any other `Pending`, `Running`
/// or an unreadable phase is [`TriggerGate::InProgress`]; `Failed` is
/// [`TriggerGate::Failed`] naming the failed children found in `children`;
/// `Succeeded` is `Clear`.
pub(super) fn trigger_gate(
    spec: Option<&TriggerSpec>,
    status: Option<&TriggerStatus>,
    children: &[Snapshot],
) -> TriggerGate {
    let Some(spec) = spec else {
        return TriggerGate::Clear;
    };
    let Some(token) = spec.manual.as_deref() else {
        return TriggerGate::Clear;
    };
    let Some(status) = status.filter(|s| s.manual.as_deref() == Some(token)) else {
        return TriggerGate::InProgress(format!(
            "token {token:?} has not been picked up by the controller yet"
        ));
    };
    match status.phase.as_ref() {
        Some(TriggerPhase::Succeeded) => TriggerGate::Clear,
        Some(TriggerPhase::Failed) => TriggerGate::Failed(failed_detail(status, children)),
        Some(TriggerPhase::Pending) | None => pending_gate(spec, status),
        Some(TriggerPhase::Running) => TriggerGate::InProgress(format!(
            "its {} Snapshot(s) are running ({})",
            status.snapshots.len(),
            status.snapshots.join(", ")
        )),
        Some(TriggerPhase::Unknown(raw)) => TriggerGate::InProgress(format!(
            "status.trigger.phase {raw:?} is not one this operator build recognizes; it is \
             re-derived on the next pass"
        )),
    }
}

fn pending_gate(spec: &TriggerSpec, status: &TriggerStatus) -> TriggerGate {
    match status.reason.as_deref() {
        Some(NO_SOURCES_MATCHED_REASON) => match spec.on_no_sources {
            OnNoSources::Defer => TriggerGate::Clear,
            OnNoSources::Hold => TriggerGate::HeldNoSources,
        },
        Some(TRIGGER_WAITING_FOR_IN_FLIGHT_REASON) => TriggerGate::InProgress(
            "it is waiting for a run of the same (repository x source) cell that is already \
             in flight (spec.trigger.concurrency: Wait)"
                .to_string(),
        ),
        Some(TRIGGER_WAITING_FOR_POLICY_REASON) => TriggerGate::InProgress(
            "it is waiting for the policy to become runnable (not suspended, every \
             repository ready)"
                .to_string(),
        ),
        Some(_) | None => TriggerGate::InProgress("it has not started yet".to_string()),
    }
}

/// What failed, for the `TriggeredRunFailed` message: the fan-out cap, or the
/// manifest children that finished `Failed` (or are gone), capped at
/// [`MAX_RECORDED_FAILED_SNAPSHOTS`] names plus "and N more".
fn failed_detail(status: &TriggerStatus, children: &[Snapshot]) -> String {
    if status.reason.as_deref() == Some(FANOUT_TOO_LARGE_REASON) {
        return format!(
            "the policy has more (repository x source) cells than the fan-out cap of \
             {FANOUT_CAP} Snapshots per run, so nothing was created. Narrow the pvcSelector \
             or the repositories first"
        );
    }
    let mut failed: Vec<String> = Vec::new();
    let mut gone = 0usize;
    for name in &status.snapshots {
        match children.iter().find(|c| c.name_any() == *name) {
            Some(c) => match finished(c) {
                Some(Finished::Failed) => failed.push(name.clone()),
                Some(Finished::Succeeded) | None => {}
            },
            None => gone += 1,
        }
    }
    if failed.is_empty() {
        return format!(
            "at least one of its {} Snapshot(s) failed or disappeared before finishing \
             (status.trigger.snapshots lists them; {gone} no longer exist)",
            status.snapshots.len()
        );
    }
    let more = failed.len().saturating_sub(MAX_RECORDED_FAILED_SNAPSHOTS);
    failed.truncate(MAX_RECORDED_FAILED_SNAPSHOTS);
    let mut listed = failed.join(", ");
    if more > 0 {
        listed.push_str(&format!(", and {more} more"));
    }
    format!(
        "Snapshot {listed} failed (of {} the token created); see its status.failure",
        status.snapshots.len()
    )
}

/// **Pure.** The children retention must not prune this pass: the manifest of
/// the CURRENT token while it is still running (from the recorded status).
/// Pruning one mid-run would make it look missing, and a missing manifest
/// child is applied again — a second run of a cell that already ran, or a
/// failure silently retried. Empty once the token is terminal or removed.
pub(super) fn trigger_prune_hold(policy: &SnapshotPolicy) -> BTreeSet<String> {
    let Some((_, Some(recorded))) = current_token(policy) else {
        return BTreeSet::new();
    };
    if recorded
        .phase
        .as_ref()
        .is_some_and(TriggerPhase::is_terminal)
    {
        return BTreeSet::new();
    }
    recorded.snapshots.iter().cloned().collect()
}
