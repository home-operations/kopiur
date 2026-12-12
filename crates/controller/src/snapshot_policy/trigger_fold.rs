//! Folding a `spec.trigger.manual` token's manifest children into its phase
//! (#871): the per-child record (`status.trigger.children`), which missing
//! children to create, and the `concurrency: Wait` in-flight check.
//!
//! **Each manifest child is created at most once.** A child is applied only
//! while it has never been observed (no `status.trigger.children` entry). Once
//! observed, its recorded phase is the truth: a finished entry is pinned, and
//! an observed child that vanishes or starts terminating before it finished is
//! recorded `Failed` ("lost"). So a child the user deleted, or one retention
//! pruned after it finished, is never run a second time for the same token,
//! and a failed child is never retried behind the user's back.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use kopiur_api::consts::{
    TRIGGER_TOKEN_ANNOTATION, TRIGGER_WAITING_FOR_IN_FLIGHT_REASON,
    TRIGGER_WAITING_FOR_POLICY_REASON, TRIGGERED_RUN_FAILED_REASON,
};
use kopiur_api::expand::MintCell;
use kopiur_api::snapshot_policy::{TriggerConcurrency, TriggerPhase, TriggerStatus};
use kopiur_api::{Origin, Snapshot, SnapshotPhase, SnapshotPolicy};

use super::run_outcome::{Finished, cell_key_of, finished};
use super::trigger::{TriggerPlan, trigger_child, trigger_hash};

/// Where each manifest child of the token stands this pass.
#[derive(Default)]
pub(super) struct ManifestFold {
    /// The per-child phases to record (`status.trigger.children`).
    phases: BTreeMap<String, TriggerPhase>,
    /// Never-observed children to apply now.
    to_mint: Vec<MintCell>,
    /// Never-observed children held by an in-flight run of their cell.
    busy: bool,
    /// Never-observed children held because the policy cannot run.
    parked: bool,
}

/// The inputs [`fold_manifest`] reads beyond the policy.
pub(super) struct FoldInputs<'a> {
    pub(super) token: &'a str,
    pub(super) status: &'a TriggerStatus,
    pub(super) runnable: bool,
    pub(super) cells: &'a [MintCell],
    pub(super) children: &'a [Snapshot],
}

/// **Pure.** Fold every name in `status.snapshots`:
///
/// * a recorded FINISHED phase (`Succeeded`/`Failed`) is pinned;
/// * present (this token's hash), not terminating ⇒ its phase is recorded
///   (`Running` until it finishes; `Unchanged` records `Succeeded`);
/// * present but terminating and unfinished, or present under another token's
///   hash ⇒ `Failed` (it can never finish for this token);
/// * absent but observed before (an entry exists) ⇒ `Failed`, lost;
/// * absent and never observed ⇒ waits while the policy cannot run; `Failed`
///   when no current cell can recreate it (its PVC no longer matches); waits
///   under `concurrency: Wait` while another run of its cell is in flight;
///   otherwise applied this pass.
pub(super) fn fold_manifest(policy: &SnapshotPolicy, inp: &FoldInputs<'_>) -> ManifestFold {
    let hash = trigger_hash(inp.token);
    let mut fold = ManifestFold::default();
    for name in &inp.status.snapshots {
        let recorded = inp.status.children.get(name);
        if let Some(p) = recorded.filter(|p| p.is_terminal()) {
            fold.phases.insert(name.clone(), p.clone());
            continue;
        }
        let child = inp.children.iter().find(|c| c.name_any() == *name);
        let observed = match (child, recorded) {
            (Some(c), _) => Some(observe(c, &hash)),
            (None, Some(_)) => Some(TriggerPhase::Failed),
            (None, None) => None,
        };
        match observed {
            Some(phase) => {
                fold.phases.insert(name.clone(), phase);
            }
            None => fold.never_observed(policy, inp, name),
        }
    }
    fold
}

/// The phase to record for a present manifest child.
fn observe(c: &Snapshot, hash: &str) -> TriggerPhase {
    if c.annotations()
        .get(TRIGGER_TOKEN_ANNOTATION)
        .map(String::as_str)
        != Some(hash)
    {
        // Another token's child under this name (an 8-hex prefix collision).
        return TriggerPhase::Failed;
    }
    match (finished(c), c.metadata.deletion_timestamp.is_some()) {
        (Some(Finished::Succeeded), _) => TriggerPhase::Succeeded,
        (Some(Finished::Failed), _) => TriggerPhase::Failed,
        (None, true) => TriggerPhase::Failed,
        (None, false) => TriggerPhase::Running,
    }
}

impl ManifestFold {
    fn never_observed(&mut self, policy: &SnapshotPolicy, inp: &FoldInputs<'_>, name: &str) {
        if !inp.runnable {
            self.parked = true;
            return;
        }
        let Some(cell) = inp.cells.iter().find(|c| c.name == *name) else {
            self.phases.insert(name.to_string(), TriggerPhase::Failed);
            return;
        };
        let wait = match policy.spec.trigger.as_ref().map(|t| t.concurrency) {
            Some(TriggerConcurrency::Allow) => false,
            Some(TriggerConcurrency::Wait) | None => {
                cell_in_flight(policy, inp.token, cell, &inp.status.snapshots, inp.children)
            }
        };
        match wait {
            true => self.busy = true,
            false => self.to_mint.push(cell.clone()),
        }
    }

    /// The plan this fold amounts to, on top of `status`.
    pub(super) fn into_plan(self, mut status: TriggerStatus, now: DateTime<Utc>) -> TriggerPlan {
        let minting = !self.to_mint.is_empty();
        let running = self.phases.values().any(|p| !p.is_terminal());
        let started = !self.phases.is_empty();
        status.children = self.phases;
        if running || minting || self.busy || self.parked {
            status.phase = Some(match started || minting {
                true => TriggerPhase::Running,
                false => TriggerPhase::Pending,
            });
            status.reason = match (self.busy, self.parked) {
                (true, _) => Some(TRIGGER_WAITING_FOR_IN_FLIGHT_REASON.to_string()),
                (false, true) => Some(TRIGGER_WAITING_FOR_POLICY_REASON.to_string()),
                (false, false) => None,
            };
            return match (minting, started) {
                (true, _) => TriggerPlan::Mint {
                    cells: self.to_mint,
                    status,
                },
                (false, true) => TriggerPlan::Track { status },
                (false, false) => TriggerPlan::Wait { status },
            };
        }
        let any_failed = status.children.values().any(|p| !succeeded(p));
        let (phase, reason) = if any_failed {
            (
                TriggerPhase::Failed,
                Some(TRIGGERED_RUN_FAILED_REASON.to_string()),
            )
        } else {
            (TriggerPhase::Succeeded, None)
        };
        status.phase = Some(phase);
        status.reason = reason;
        status.completed_at = Some(now.to_rfc3339());
        TriggerPlan::Track { status }
    }
}

/// Exhaustive over [`TriggerPhase`]: a finished child that succeeded.
fn succeeded(p: &TriggerPhase) -> bool {
    match p {
        TriggerPhase::Succeeded => true,
        TriggerPhase::Pending
        | TriggerPhase::Running
        | TriggerPhase::Failed
        | TriggerPhase::Unknown(_) => false,
    }
}

/// Whether a run of `cell` other than this token's own manifest children is
/// in flight — what `concurrency: Wait` waits for. Any scheduled or manual run
/// of the same (repository x source) cell counts, including an EARLIER token's
/// child (never cancelled); catalog rows (discovered, adopted, replicated)
/// never run a mover and never hold it.
fn cell_in_flight(
    policy: &SnapshotPolicy,
    token: &str,
    cell: &MintCell,
    manifest: &[String],
    children: &[Snapshot],
) -> bool {
    let key = cell_key_of(policy, &trigger_child(policy, token, cell));
    children
        .iter()
        .filter(|c| !manifest.contains(&c.name_any()))
        .filter(|c| run_in_flight(c))
        .any(|c| cell_key_of(policy, c) == key)
}

/// Whether `s` is a backup run still going. Exhaustive over [`Origin`] and
/// [`SnapshotPhase`]: a not-yet-observed child (no phase) is in flight; a
/// terminating one, a finished one, or a phase this build can't read is not
/// (never wedge a trigger on a value we can't interpret).
fn run_in_flight(s: &Snapshot) -> bool {
    if s.metadata.deletion_timestamp.is_some() {
        return false;
    }
    match crate::snapshot::resolve_origin(s) {
        Some(Origin::Scheduled | Origin::Manual) => {}
        Some(Origin::Discovered | Origin::Adopted | Origin::Replicated) | None => return false,
    }
    match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
        None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
        Some(
            SnapshotPhase::Succeeded
            | SnapshotPhase::Unchanged
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unknown(_),
        ) => false,
    }
}
