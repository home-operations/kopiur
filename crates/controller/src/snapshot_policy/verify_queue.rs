//! The `VerificationQueued` policy condition (#892): whether a due verify of
//! this policy waits behind its repository's
//! `spec.concurrency.maxConcurrentVerifyJobs`, written only on a transition.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use super::reconcile::PolicyPass;
use crate::consts::{
    NOT_WAITING_FOR_VERIFY_SLOT_REASON, VERIFICATION_QUEUED_CONDITION, VERIFY_SLOT_ACQUIRED_REASON,
    WAITING_FOR_VERIFY_SLOT_REASON,
};
use crate::error::Result;
use crate::io;
use crate::verification::VerifyCellOutcome;

/// The Event `action` for entering the verify queue.
const WAIT_FOR_VERIFY_SLOT_ACTION: &str = "WaitForVerifySlot";

/// Where a policy's first queued verify cell is waiting: the repository, as a
/// pool message names it, and the counts it was refused at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VerifyQueuedOn {
    /// `Repository` or `ClusterRepository`.
    pub(super) repo_kind: &'static str,
    /// [`crate::pool::repo_display`] of the repository.
    pub(super) repo: String,
    /// Effective live verify Jobs on it.
    pub(super) live: usize,
    /// Its verify cap.
    pub(super) cap: std::num::NonZeroUsize,
}

/// One pass's verify-queue state for the whole policy, folded over its cells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum VerifyQueueState {
    /// A cell waits for a verify slot (the first such cell).
    Queued(VerifyQueuedOn),
    /// No cell waits, and a cell was admitted (its Job created) this pass.
    Acquired,
    /// No cell waits and none was admitted: not due, held by the policy's own
    /// sequencing, running, unconfigured — or the pass never ran the verify
    /// grid at all (a suspended or fully parked policy).
    #[default]
    NotWaiting,
}

impl VerifyQueueState {
    /// Fold one cell's outcome in: a waiting cell wins (the first one is
    /// named), then an admitted one. Exhaustive over [`VerifyCellOutcome`], so
    /// a new outcome must decide here what it means for the queue.
    pub(super) fn observe(
        self,
        outcome: VerifyCellOutcome,
        rref: &kopiur_api::common::RepositoryRef,
    ) -> Self {
        match (self, outcome) {
            (queued @ Self::Queued(_), _) => queued,
            (_, VerifyCellOutcome::Queued { live, cap }) => Self::Queued(VerifyQueuedOn {
                repo_kind: rref.kind.kind_str(),
                repo: crate::pool::repo_display(rref),
                live,
                cap,
            }),
            (_, VerifyCellOutcome::Spawned) => Self::Acquired,
            (
                state,
                VerifyCellOutcome::Unconfigured
                | VerifyCellOutcome::NotDue
                | VerifyCellOutcome::Held
                | VerifyCellOutcome::Running
                | VerifyCellOutcome::Finished,
            ) => state,
        }
    }
}

/// **Pure.** The user-facing message while a verify waits: which repository,
/// how full its verify cap is, and that it needs no action. Counts are safe in
/// it because the condition is only rewritten on a transition, never on every
/// queued pass.
pub(super) fn verification_queued_message(on: &VerifyQueuedOn) -> String {
    format!(
        "a due verification is waiting for a free verify slot on {} {}: {}/{} verify Jobs \
         running (spec.concurrency.maxConcurrentVerifyJobs). It starts on its own when one \
         finishes, oldest due first. To run more at once, raise maxConcurrentVerifyJobs on the \
         repository, or set it to 0 for no limit",
        on.repo_kind,
        on.repo,
        on.live,
        on.cap.get()
    )
}

/// **Pure.** The FULL conditions array with `VerificationQueued` upserted, or
/// `None` when nothing transitions:
///
/// - `Queued`, and the condition is not already `True` → `True` /
///   `WaitingForVerifySlot`;
/// - `Acquired` while `True` → `False` / `VerifySlotAcquired`;
/// - `NotWaiting` while `True` → `False` / `NotWaitingForVerifySlot` (it
///   stopped waiting without a verify starting, so claiming a slot would lie);
/// - otherwise `None`. A policy that has never queued never grows the
///   condition, and a steady state writes nothing, so a busy queue does not
///   rewrite the status every 30–60s.
///
/// The whole array, not one element: a status merge patch replaces arrays.
pub(super) fn verification_queued_conditions(
    existing: &[Condition],
    state: &VerifyQueueState,
    generation: Option<i64>,
) -> Option<Vec<Condition>> {
    let is_true = existing
        .iter()
        .any(|c| c.type_ == VERIFICATION_QUEUED_CONDITION && c.status == "True");
    let (status, reason, message) = match (state, is_true) {
        (VerifyQueueState::Queued(on), false) => (
            true,
            WAITING_FOR_VERIFY_SLOT_REASON,
            verification_queued_message(on),
        ),
        (VerifyQueueState::Acquired, true) => (
            false,
            VERIFY_SLOT_ACQUIRED_REASON,
            "a verification of this policy started; none is waiting for a verify slot".into(),
        ),
        (VerifyQueueState::NotWaiting, true) => (
            false,
            NOT_WAITING_FOR_VERIFY_SLOT_REASON,
            "no verification of this policy is waiting for a verify slot".into(),
        ),
        (VerifyQueueState::Queued(_), true)
        | (VerifyQueueState::Acquired | VerifyQueueState::NotWaiting, false) => return None,
    };
    Some(io::upsert_condition(
        existing,
        VERIFICATION_QUEUED_CONDITION,
        status,
        reason,
        &message,
        generation,
    ))
}

/// **Pure.** For the parked paths that skip the verify grid (a suspended
/// policy, a policy whose every repository is held): fold the neutral heal
/// into the conditions they are about to write, so a standing
/// `VerificationQueued=True` does not go on claiming a verify "starts on its
/// own" while nothing will run. Unchanged when the condition is not `True`.
pub(super) fn heal_parked_verification_queue(
    conditions: Vec<Condition>,
    generation: Option<i64>,
) -> Vec<Condition> {
    verification_queued_conditions(&conditions, &VerifyQueueState::NotWaiting, generation)
        .unwrap_or(conditions)
}

/// Write `VerificationQueued` on a transition, with one `Normal` Event on
/// entering the queue.
///
/// Runs AFTER the pass's main status patch, so it is a second condition writer
/// in this reconcile, and it shares the array with the verify mover's
/// `Verified` upsert. The cheap pre-check uses the pass-start conditions (no
/// GET on the common no-transition pass); the write itself goes through
/// [`io::rewrite_live_conditions`], which builds on the LIVE array under a
/// `resourceVersion` precondition, so it neither undoes the main patch nor
/// erases a `Verified` the mover upserted meanwhile. A failed re-read is
/// returned as the error it is: nothing is ever patched from the pass-start
/// copy. `observedGeneration` stays the generation this pass observed.
pub(super) async fn record_verification_queued(
    pass: &PolicyPass<'_>,
    state: &VerifyQueueState,
) -> Result<()> {
    if verification_queued_conditions(&pass.existing, state, pass.generation).is_none() {
        return Ok(());
    }
    let written = io::rewrite_live_conditions(&pass.api, &pass.name, |live| {
        verification_queued_conditions(live, state, pass.generation)
    })
    .await?;
    if !written {
        return Ok(());
    }
    if let VerifyQueueState::Queued(on) = state {
        io::publish_normal_event(
            pass.ctx,
            pass.config,
            WAITING_FOR_VERIFY_SLOT_REASON,
            WAIT_FOR_VERIFY_SLOT_ACTION,
            &verification_queued_message(on),
        )
        .await;
        tracing::info!(
            policy = %pass.name,
            namespace = %pass.namespace,
            repository = %on.repo,
            live = on.live,
            cap = on.cap.get(),
            "verification queued behind the repository's verify cap"
        );
    }
    Ok(())
}

/// Record the pass's verify-queue state, THEN fail the pass with the first
/// error a verify cell returned, if one did.
///
/// In that order so a failing cell never leaves a stale
/// `VerificationQueued=True` behind. Only one error can be returned: the
/// cell's is the one the user has to act on, so when recording fails as well
/// that second error is logged at `warn`, never dropped.
pub(super) async fn record_queue_then_fail(
    pass: &PolicyPass<'_>,
    state: &VerifyQueueState,
    cell_error: Option<crate::error::Error>,
) -> Result<()> {
    let recorded = record_verification_queued(pass, state).await;
    let Some(cell_error) = cell_error else {
        return recorded;
    };
    if let Err(record_error) = recorded {
        tracing::warn!(
            policy = %pass.name,
            namespace = %pass.namespace,
            error = %record_error,
            "could not record the VerificationQueued condition in a pass where a \
             verification also failed; the next pass retries"
        );
    }
    Err(cell_error)
}
