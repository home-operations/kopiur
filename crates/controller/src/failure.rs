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
mod tests {
    use super::*;

    fn block(class: KopiaErrorClass, op: Option<KopiaOp>) -> FailureBlock {
        FailureBlock {
            kopia_error_class: class.as_str().to_string(),
            message: "m".into(),
            stderr_tail: None,
            exit_code: Some(1),
            retry_recommended: true,
            op: op.map(|o| o.as_str().to_string()),
        }
    }

    #[test]
    fn no_failure_block_is_no_evidence_not_an_outage() {
        // The retry decision must never read "the mover said nothing" as "the
        // repository was unreachable".
        assert_eq!(failure_shape(None), FailureShape::NoEvidence);
    }

    #[test]
    fn an_outage_before_the_write_is_unreachable() {
        for op in [
            KopiaOp::RepositoryConnect,
            KopiaOp::RestoreSnapshotList,
            KopiaOp::RestorePathProbe,
        ] {
            assert_eq!(
                failure_shape(Some(&block(
                    KopiaErrorClass::RepositoryUnavailable,
                    Some(op)
                ))),
                FailureShape::RepositoryUnreachable,
                "{op:?}"
            );
        }
    }

    #[test]
    fn an_outage_during_or_at_an_unplaced_op_is_mid_write() {
        assert_eq!(
            failure_shape(Some(&block(
                KopiaErrorClass::RepositoryUnavailable,
                Some(KopiaOp::SnapshotRestore)
            ))),
            FailureShape::RepositoryLostMidWrite
        );
        // No op, or one a newer mover reports: assume the target may be dirty.
        assert_eq!(
            failure_shape(Some(&block(KopiaErrorClass::RepositoryUnavailable, None))),
            FailureShape::RepositoryLostMidWrite
        );
        let mut newer = block(KopiaErrorClass::RepositoryUnavailable, None);
        newer.op = Some("some future op".into());
        assert_eq!(
            failure_shape(Some(&newer)),
            FailureShape::RepositoryLostMidWrite
        );
    }

    #[test]
    fn a_connect_failure_of_another_class_is_not_an_outage() {
        for class in [KopiaErrorClass::AuthFailure, KopiaErrorClass::NotFound] {
            assert_eq!(
                failure_shape(Some(&block(class, Some(KopiaOp::RepositoryConnect)))),
                FailureShape::RepositoryOther,
                "{class:?}"
            );
        }
    }

    #[test]
    fn a_source_or_target_failure_is_other() {
        assert_eq!(
            failure_shape(Some(&block(
                KopiaErrorClass::NotFound,
                Some(KopiaOp::SnapshotCreate)
            ))),
            FailureShape::Other
        );
        assert_eq!(
            failure_shape(Some(&block(KopiaErrorClass::NotFound, None))),
            FailureShape::Other
        );
    }

    #[test]
    fn only_a_failure_placed_outside_the_repository_skips_the_nudge() {
        for (shape, nudges) in [
            (FailureShape::NoEvidence, true),
            (FailureShape::RepositoryUnreachable, true),
            (FailureShape::RepositoryLostMidWrite, true),
            (FailureShape::RepositoryOther, true),
            (FailureShape::Other, false),
        ] {
            assert_eq!(shape.nudges_repository(), nudges, "{shape:?}");
        }
    }
}
