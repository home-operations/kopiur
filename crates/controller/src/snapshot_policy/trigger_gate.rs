//! What the `spec.trigger.manual` token's state means for the rest of the
//! policy pass (#871): the [`TriggerGate`] the readiness fold reads, and the
//! prune hold that keeps an in-flight token's children out of retention.

use std::collections::BTreeSet;

use kube::ResourceExt;

use kopiur_api::consts::{
    FANOUT_TOO_LARGE_REASON, NO_SOURCES_MATCHED_REASON, TRIGGER_SOURCES_INVALID_REASON,
    TRIGGER_WAITING_FOR_IN_FLIGHT_REASON, TRIGGER_WAITING_FOR_POLICY_REASON,
};
use kopiur_api::snapshot_policy::{OnNoSources, TriggerPhase, TriggerSpec, TriggerStatus};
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
        Some(TriggerPhase::Running) => TriggerGate::InProgress(running_detail(status)),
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

/// What is still going, for the `TriggeredRunInProgress` message: the
/// children recorded `Running` (never a terminating or lost one — those are
/// recorded `Failed`), and how many are not created yet.
fn running_detail(status: &TriggerStatus) -> String {
    let in_flight: Vec<&str> = status
        .children
        .iter()
        .filter(|(_, p)| !p.is_terminal())
        .map(|(n, _)| n.as_str())
        .collect();
    let not_created = status
        .snapshots
        .iter()
        .filter(|n| !status.children.contains_key(*n))
        .count();
    let mut out = match in_flight.is_empty() {
        true => "none of its Snapshots is running yet".to_string(),
        false => format!("Snapshot {} still running", capped(&in_flight)),
    };
    if not_created > 0 {
        out.push_str(&format!(
            "; {not_created} of its {} Snapshot(s) not created yet",
            status.snapshots.len()
        ));
    }
    out
}

/// What failed, for the `TriggeredRunFailed` message: the fan-out cap, an
/// unexpandable source set, or the children recorded `Failed` — split into the
/// ones whose `Snapshot` still shows `Failed`, and the ones that are gone. A
/// gone one may have failed and since been pruned, or been deleted (or be
/// terminating) before it finished, or never have been creatable because its
/// PVC no longer matches — the record alone cannot tell which, so the message
/// names all three. Each list is capped at [`MAX_RECORDED_FAILED_SNAPSHOTS`](kopiur_api::snapshot_schedule::MAX_RECORDED_FAILED_SNAPSHOTS)
/// names plus "and N more".
fn failed_detail(status: &TriggerStatus, children: &[Snapshot]) -> String {
    if status.reason.as_deref() == Some(FANOUT_TOO_LARGE_REASON) {
        return format!(
            "the policy has more (repository x source) cells than the fan-out cap of \
             {FANOUT_CAP} Snapshots per run, so nothing was created. Narrow the pvcSelector \
             or the repositories first"
        );
    }
    if status.reason.as_deref() == Some(TRIGGER_SOURCES_INVALID_REASON) {
        return "the policy's sources could not be expanded into Snapshots (for example two \
                matched PVCs resolve to the same kopia source path), so nothing was created. \
                The exact error is in the TriggeredRunFailed Warning Event and the controller \
                log. Fix the sources, then set a new token"
            .to_string();
    }
    let mut failed: Vec<&str> = Vec::new();
    let mut lost: Vec<&str> = Vec::new();
    for (name, phase) in &status.children {
        match phase {
            TriggerPhase::Failed => {}
            TriggerPhase::Pending
            | TriggerPhase::Running
            | TriggerPhase::Succeeded
            | TriggerPhase::Unknown(_) => continue,
        }
        let ran_and_failed = children.iter().any(|c| {
            c.name_any() == *name
                && c.metadata.deletion_timestamp.is_none()
                && finished(c) == Some(Finished::Failed)
        });
        match ran_and_failed {
            true => failed.push(name),
            false => lost.push(name),
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if !failed.is_empty() {
        parts.push(format!(
            "Snapshot {} failed (see its status.failure)",
            capped(&failed)
        ));
    }
    if !lost.is_empty() {
        parts.push(format!(
            "Snapshot {} failed, or was deleted before it finished (its Snapshot is gone), \
             or could not be created because its PVC no longer matches the policy",
            capped(&lost)
        ));
    }
    if parts.is_empty() {
        return "status.trigger.children lists which of its Snapshots failed".to_string();
    }
    parts.join("; ")
}

/// `names` joined, at most [`MAX_RECORDED_FAILED_SNAPSHOTS`](kopiur_api::snapshot_schedule::MAX_RECORDED_FAILED_SNAPSHOTS) plus "and N more"
/// ([`crate::run_outcome::cap_names`]).
fn capped(names: &[&str]) -> String {
    crate::run_outcome::cap_names(names, names.len())
}

/// **Pure.** The children retention must not prune this pass: the manifest of
/// the CURRENT token while it is still running (from the recorded status).
/// Pruning one mid-run would make it vanish: only a never-observed child is
/// applied, and an observed one that vanishes is recorded `Failed`, so a
/// pruned child would fail the token for a run that never failed. Empty once
/// the token is terminal or removed.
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
