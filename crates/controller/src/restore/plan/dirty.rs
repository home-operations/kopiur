//! #813: what can be done about a restore target a failed mover may have left
//! partially written, and the re-run / re-launch gates that follow from it.

use kopiur_api::{RestoreClaimStatus, RestoreTarget};

use super::{repository_retry_message, restore_awaiting_launch};

// --- #813: retrying a restore after a repository outage ----------------------

/// What can be done about a restore target that a failed mover may have left
/// partially written. Exhaustive: match it without a `_` arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::restore) enum DirtyTarget {
    /// A re-run overwrites whatever a failed attempt left, so retrying in place
    /// is safe.
    Rerunnable,
    /// A re-run would NOT replace partial data (`skipExisting`, or
    /// `overwriteFiles: false`), but the target is a prime PVC this operator
    /// created and nothing else uses, so it can be deleted and provisioned anew.
    Recreatable,
    /// Neither: a user's PVC under non-overwriting options, or a command's
    /// stdin that already received part of the stream. Never retried once the
    /// mover may have written.
    Unsafe,
}

/// Whether a second run of the same restore replaces what a failed first run
/// left behind. Pure. kopia overwrites files by default; `skipExisting` and
/// `overwriteFiles: false` both make it keep a truncated file.
pub(in crate::restore) fn rerun_overwrites(
    options: Option<&kopiur_api::restore::RestoreOptions>,
) -> bool {
    let Some(o) = options else {
        return true;
    };
    // Any of these makes kopia keep (or refuse) something a failed run left.
    o.skip_existing != Some(true)
        && o.overwrite_files != Some(false)
        && o.overwrite_directories != Some(false)
        && o.overwrite_symlinks != Some(false)
}

/// Whether the Restore-LEVEL repository gate applies: the restore has not
/// launched, and it is not a populator that already has claim records. Pure.
///
/// A populator's phase is the aggregate of its claims, and that aggregate
/// reads `Pending` whenever every unsettled claim is merely waiting, which
/// since #813 includes waiting to retry. Holding such a populator as a whole
/// would stop the fan-out, so a NEW claim would get no record at all and an
/// unrelated sibling could not be finished. Once a populator has claim
/// records, each claim's own hold ([`claim_repository_hold`](super::claim_repository_hold)) decides.
pub(in crate::restore) fn gate_awaits_launch(
    status: Option<&kopiur_api::RestoreStatus>,
    serves_claims: bool,
) -> bool {
    let has_claims = status.is_some_and(|s| !s.claims.is_empty());
    restore_awaiting_launch(status.and_then(|s| s.phase.as_ref())) && !(serves_claims && has_claims)
}

/// Whether this claim's prime PVC must be deleted before the next attempt: a
/// retry was recorded with the prime dropped from the record, which only the
/// "may hold partial data a re-run would keep" case does. Pure.
///
/// The delete itself is issued after the status patch and can fail to land
/// (or the controller can restart in between). This is what makes the next
/// attempt check, instead of writing into the old prime.
pub(in crate::restore) fn prime_recreate_pending(prev: Option<&RestoreClaimStatus>) -> bool {
    prev.is_some_and(|p| p.retry.is_some() && p.pvc_prime.is_none())
}

/// The message for a claim that is still waiting to retry: the one already on
/// its record, so it does not change between passes. Recomputed only when the
/// record does not carry one. Pure.
pub(in crate::restore) fn carried_retry_message(
    prev: Option<&RestoreClaimStatus>,
    subject: &str,
    retry: &kopiur_api::RestoreRetryStatus,
    repository: Option<&str>,
) -> String {
    prev.filter(|p| p.reason.as_deref() == Some(crate::consts::AWAITING_REPOSITORY_RETRY_REASON))
        .and_then(|p| p.message.clone())
        .unwrap_or_else(|| repository_retry_message(subject, retry, repository))
}

/// The [`DirtyTarget`] of a populator claim: its prime PVC is ours to recreate.
pub(in crate::restore) fn populator_dirty_target(
    options: Option<&kopiur_api::restore::RestoreOptions>,
) -> DirtyTarget {
    if rerun_overwrites(options) {
        DirtyTarget::Rerunnable
    } else {
        DirtyTarget::Recreatable
    }
}

/// The [`DirtyTarget`] of a direct restore. Exhaustive over [`RestoreTarget`]:
/// a user's PVC can be re-run into only when the re-run overwrites, and a
/// stream target can never be fed twice.
pub(in crate::restore) fn direct_dirty_target(
    target: &RestoreTarget,
    options: Option<&kopiur_api::restore::RestoreOptions>,
) -> DirtyTarget {
    match target {
        RestoreTarget::Pvc(_) | RestoreTarget::PvcRef(_) => {
            if rerun_overwrites(options) {
                DirtyTarget::Rerunnable
            } else {
                DirtyTarget::Unsafe
            }
        }
        RestoreTarget::StreamExec(_) => DirtyTarget::Unsafe,
        // A populator is driven per claim, never through the direct path.
        RestoreTarget::Populator(_) => DirtyTarget::Unsafe,
    }
}
