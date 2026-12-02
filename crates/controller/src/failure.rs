//! What a mover's failure block says about WHY a run failed, as a closed set.
//!
//! Two callers need this and must not disagree:
//!
//! - the "nudge the repository to re-probe" gate (Snapshot, Maintenance,
//!   replication), which wants to know whether the backend is the likely culprit;
//! - the Restore reconciler's retry decision (#813), which wants to know whether
//!   the failure was the repository being unreachable and, if so, whether the
//!   mover could already have written into the target.
//!
//! Everything here is a pure function over [`FailureBlock`].

use kopiur_api::common::FailureBlock;
use kopiur_kopia::KopiaErrorClass;
use kopiur_mover::error::KopiaOp;

/// The shape of a mover failure. Exhaustive: match it without a `_` arm, so a
/// new shape must be classified by every caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureShape {
    /// No failure block at all: the mover never reported (it was killed, or the
    /// controller stamped the failure itself). Nothing is known about the cause.
    NoEvidence,
    /// The repository could not be reached, and the failing operation runs
    /// BEFORE anything is written to a restore target (connect, or listing /
    /// probing the snapshot).
    RepositoryUnreachable,
    /// The repository could not be reached during an operation that writes (or
    /// that this build cannot place), so the target may hold partial data.
    RepositoryLostMidWrite,
    /// The repository connect failed for another reason (wrong password, access
    /// denied, not found). The backend is involved, but waiting will not fix it.
    RepositoryOther,
    /// Anything else: a source or target problem, not the repository.
    Other,
}

/// The restore-mover operations that run before the target is written. A
/// repository outage here cannot have left partial data behind. Built from
/// [`KopiaOp::as_str`], so a label rename breaks compilation here instead of
/// silently changing the classification.
fn pre_write_restore_op(op: &str) -> bool {
    [
        KopiaOp::RepositoryConnect,
        KopiaOp::RestoreSnapshotList,
        KopiaOp::RestorePathProbe,
    ]
    .iter()
    .any(|known| known.as_str() == op)
}

/// Classify a mover failure block. Pure.
///
/// An op this build does not recognise (or a missing one) with the
/// `RepositoryUnavailable` class is [`FailureShape::RepositoryLostMidWrite`]:
/// the conservative reading, because a caller treats "mid-write" as "the target
/// may be dirty".
pub(crate) fn failure_shape(failure: Option<&FailureBlock>) -> FailureShape {
    let Some(f) = failure else {
        return FailureShape::NoEvidence;
    };
    let unavailable = f.kopia_error_class == KopiaErrorClass::RepositoryUnavailable.as_str();
    let op = f.op.as_deref();
    if unavailable {
        return if op.is_some_and(pre_write_restore_op) {
            FailureShape::RepositoryUnreachable
        } else {
            FailureShape::RepositoryLostMidWrite
        };
    }
    if op == Some(KopiaOp::RepositoryConnect.as_str()) {
        FailureShape::RepositoryOther
    } else {
        FailureShape::Other
    }
}

impl FailureShape {
    /// Whether the repository should be asked to re-probe after this failure.
    ///
    /// `NoEvidence` is fail-safe `true`: with nothing saying the failure was
    /// source-level, still nudge. The nudge is cheap, rate-limited and
    /// Ready-gated. Only a failure positively placed outside the repository
    /// skips it (#345).
    pub(crate) fn nudges_repository(self) -> bool {
        match self {
            FailureShape::NoEvidence
            | FailureShape::RepositoryUnreachable
            | FailureShape::RepositoryLostMidWrite
            | FailureShape::RepositoryOther => true,
            FailureShape::Other => false,
        }
    }
}

#[cfg(test)]
mod tests;
