//! The `VerificationQueued` policy condition (#892): written after the verify
//! grid runs, only when a policy starts or stops waiting for a verify slot
//! under its repository's `spec.concurrency.maxConcurrentVerifyJobs`.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use super::reconcile::PolicyPass;
use super::verify_schedule::VerifyQueuedOn;
use crate::consts::{
    VERIFICATION_QUEUED_CONDITION, VERIFY_SLOT_ACQUIRED_REASON, WAITING_FOR_VERIFY_SLOT_REASON,
};
use crate::error::Result;
use crate::io;

/// The Event `action` for entering the verify queue.
const WAIT_FOR_VERIFY_SLOT_ACTION: &str = "WaitForVerifySlot";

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

/// The static message for the heal: nothing of this policy waits any more.
pub(super) const VERIFY_SLOT_ACQUIRED_MESSAGE: &str =
    "no verification of this policy is waiting for a verify slot";

/// **Pure.** The FULL conditions array with `VerificationQueued` upserted, or
/// `None` when nothing transitions:
///
/// - queued, and the condition is not already `True` → `True` /
///   `WaitingForVerifySlot`;
/// - not queued, and the condition is `True` → `False` / `VerifySlotAcquired`;
/// - otherwise `None`. A policy that has never queued never grows the
///   condition, and a steady queued (or steady healed) policy writes nothing,
///   so a busy queue does not rewrite the status every 30–60s.
///
/// The whole array, not one element: a status merge patch replaces arrays.
pub(super) fn verification_queued_conditions(
    existing: &[Condition],
    queued: Option<&VerifyQueuedOn>,
    generation: Option<i64>,
) -> Option<Vec<Condition>> {
    let is_true = existing
        .iter()
        .any(|c| c.type_ == VERIFICATION_QUEUED_CONDITION && c.status == "True");
    match (queued, is_true) {
        (Some(on), false) => Some(io::upsert_condition(
            existing,
            VERIFICATION_QUEUED_CONDITION,
            true,
            WAITING_FOR_VERIFY_SLOT_REASON,
            &verification_queued_message(on),
            generation,
        )),
        (None, true) => Some(io::upsert_condition(
            existing,
            VERIFICATION_QUEUED_CONDITION,
            false,
            VERIFY_SLOT_ACQUIRED_REASON,
            VERIFY_SLOT_ACQUIRED_MESSAGE,
            generation,
        )),
        (Some(_), true) | (None, false) => None,
    }
}

/// Write `VerificationQueued` on a transition, with one `Normal` Event on
/// entering the queue.
///
/// Runs AFTER the pass's main status patch, so it is a second condition writer
/// in this reconcile: the cheap pre-check uses the pass-start conditions (no
/// GET on the common no-transition pass), and the array it writes is built on
/// the LIVE conditions ([`io::live_conditions`]) so it neither undoes the main
/// patch nor erases a `Verified` the verify mover upserted meanwhile.
/// `observedGeneration` stays the generation this pass observed.
pub(super) async fn record_verification_queued(
    pass: &PolicyPass<'_>,
    queued: Option<&VerifyQueuedOn>,
) -> Result<()> {
    if verification_queued_conditions(&pass.existing, queued, pass.generation).is_none() {
        return Ok(());
    }
    let live = io::live_conditions(&pass.api, &pass.name, pass.config).await;
    let Some(conditions) = verification_queued_conditions(&live, queued, pass.generation) else {
        return Ok(());
    };
    io::patch_status(
        &pass.api,
        &pass.name,
        serde_json::json!({ "conditions": conditions }),
    )
    .await?;
    if let Some(on) = queued {
        let message = verification_queued_message(on);
        io::publish_normal_event(
            pass.ctx,
            pass.config,
            WAITING_FOR_VERIFY_SLOT_REASON,
            WAIT_FOR_VERIFY_SLOT_ACTION,
            &message,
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
