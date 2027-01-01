//! The pure failure mapping: kopia / mover errors → the persisted
//! [`FailureBlock`], and the bounded log tail a terminal failure carries.

use kopiur_kopia::KopiaError;

use super::FailureBlock;

// Doc-link targets only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use super::StatusUpdate;
#[cfg(doc)]
use crate::error::MoverError;

/// Build a [`FailureBlock`] from a bare kopia error; the class, stderr tail,
/// exit code, and retry hint all carry through. (A free function, not
/// `From<&KopiaError>`: both types are foreign here, so the impl would violate
/// the orphan rule.)
///
/// ```
/// use kopiur_kopia::{KopiaError, KopiaErrorClass};
/// use kopiur_mover::status::failure_block_from_kopia;
///
/// let err = KopiaError::NonZeroExit {
///     args: "repository connect".into(),
///     code: Some(1),
///     class: KopiaErrorClass::AuthFailure,
///     stderr_tail: "invalid repository password".into(),
/// };
/// let fb = failure_block_from_kopia(&err);
/// assert_eq!(fb.kopia_error_class, "AuthFailure");
/// assert_eq!(fb.exit_code, Some(1));
/// assert_eq!(fb.stderr_tail.as_deref(), Some("invalid repository password"));
/// // A wrong password is not worth a blind retry.
/// assert!(!fb.retry_recommended);
/// ```
pub fn failure_block_from_kopia(err: &KopiaError) -> FailureBlock {
    let class = err.class();
    let exit_code = match err {
        KopiaError::NonZeroExit { code, .. } => *code,
        _ => None,
    };
    FailureBlock {
        kopia_error_class: class.as_str().to_string(),
        message: err.to_string(),
        stderr_tail: err.stderr_tail().map(str::to_string),
        exit_code,
        retry_recommended: class.is_retryable(),
        // No `KopiaOp` in scope here — the bare `KopiaError` carries only its
        // raw argv string, not the mover's stable op label. Callers that know
        // the op wrap the error in `MoverError::Kopia` first (see the
        // `From<&MoverError>` impl below, which does populate `op`).
        op: None,
    }
}

impl From<&crate::error::MoverError> for FailureBlock {
    /// Map a typed mover failure to the persisted block. The structured error
    /// is stringified **only here**, at the status surface; a kopia-backed
    /// failure carries its stderr tail and exit code through, and the class +
    /// retry hint always come from [`MoverError::kopia_class`]
    /// (`crate::error::MoverError::kopia_class`) so they cannot drift from the
    /// message.
    fn from(err: &crate::error::MoverError) -> Self {
        use crate::error::{
            MoverError, ReplicationError, RestoreError, ServerRunError, SpecError, VerifyError,
        };
        // `op` is the stable label of the kopia invocation that failed
        // ([`KopiaOp::as_str`](crate::error::KopiaOp::as_str)); everything
        // else failed outside a kopia invocation, so there is no op to record.
        let (stderr_tail, exit_code, op) = match err {
            MoverError::Kopia { op, source } | MoverError::SnapshotIdGone { op, source, .. } => (
                source.stderr_tail().map(str::to_string),
                match source {
                    KopiaError::NonZeroExit { code, .. } => *code,
                    KopiaError::Spawn { .. }
                    | KopiaError::Json { .. }
                    | KopiaError::EmptyOutput { .. }
                    // kopia was killed on purpose, so its exit code says nothing
                    // about the failure — the producer's does, and it is in the
                    // message. Same for a producer that wrote nothing: kopia never
                    // got to EOF, so there is no exit status of its own to report.
                    | KopiaError::StdinProducerFailed { .. }
                    | KopiaError::StdinProducerWroteNothing { .. }
                    // The CONSUMER's pipe broke, not kopia's. kopia may still be
                    // mid-stream when we give up on the sink, so whatever it exits
                    // with describes the teardown, not the failure.
                    | KopiaError::OutputSink { .. }
                    | KopiaError::Timeout { .. } => None,
                },
                Some(op.as_str().to_string()),
            ),
            MoverError::BootstrapFailed { .. }
            | MoverError::Spec(
                SpecError::WorkSpecPathMissing
                | SpecError::WorkSpecRead { .. }
                | SpecError::WorkSpecParse { .. }
                | SpecError::ServerSpecPathMissing
                | SpecError::ServerSpecRead { .. }
                | SpecError::ServerSpecParse { .. },
            )
            | MoverError::CredentialStagingDir { .. }
            | MoverError::CredentialWrite { .. }
            | MoverError::ReadyMarkerWrite { .. }
            | MoverError::Verify(
                VerifyError::VerifyNoSnapshot { .. }
                | VerifyError::VerifyNoVisibleSnapshot { .. }
                | VerifyError::ScratchNotWritable { .. }
                | VerifyError::SuccessExprFalse { .. }
                | VerifyError::SuccessExprEval { .. },
            )
            | MoverError::Restore(
                RestoreError::RestoreNoSnapshot { .. }
                | RestoreError::RestoreNoVisibleSnapshot { .. }
                | RestoreError::RestoreAsOfInvalid { .. }
                | RestoreError::RestorePathsMissing { .. }
                | RestoreError::PartialRestoreInvalid { .. }
                | RestoreError::RestoreTargetDir { .. }
                | RestoreError::RestoreTargetSymlink { .. },
            )
            // A failed dump command / unresolvable pod is the user's config, not a
            // transient fault: re-running the same Job re-runs the same command.
            | MoverError::StreamPodResolve { .. }
            | MoverError::StreamExecFailed { .. }
            | MoverError::KubeClient { .. }
            | MoverError::StatusPatch { .. }
            | MoverError::StatusRead { .. }
            | MoverError::ResultSerialize { .. }
            | MoverError::ResultConfigMapPatch { .. }
            | MoverError::ResultConfigMapRead { .. }
            | MoverError::Telemetry(_)
            | MoverError::BatchDeleteIncomplete { .. }
            | MoverError::SeedPasswordMissing { .. }
            | MoverError::Server(
                ServerRunError::OperationNeedsStorage { .. }
                | ServerRunError::SettingNeedsStorage { .. }
                | ServerRunError::ReadOnlyRepository { .. }
                | ServerRunError::CaBundleInvalid(_)
                | ServerRunError::CaFileNotInEnvironment { .. }
                | ServerRunError::CaFileWrite { .. }
                | ServerRunError::DeletesRefused { .. },
            )
            | MoverError::Replication(
                ReplicationError::DestPasswordMissing { .. }
                | ReplicationError::RetentionNotPinned { .. }
                | ReplicationError::MigrateIncomplete { .. }
                | ReplicationError::CopyCrSyncIncomplete { .. }
                | ReplicationError::ReplicationCrList { .. }
                | ReplicationError::PruneIncomplete { .. },
            ) => (None, None, None),
        };
        FailureBlock {
            kopia_error_class: err.kopia_class().as_str().to_string(),
            message: err.to_string(),
            stderr_tail,
            exit_code,
            retry_recommended: err.retry_recommended(),
            op,
        }
    }
}

/// Truncate to the LAST [`MAX_LOG_TAIL_BYTES`] bytes (the newest output is the
/// actionable part), cutting on a `char` boundary and preferring to start at the
/// first whole line after the cut. Pure.
pub fn capped_tail(s: &str) -> String {
    use kopiur_api::common::MAX_LOG_TAIL_BYTES;
    if s.len() <= MAX_LOG_TAIL_BYTES {
        return s.to_string();
    }
    let mut start = s.len() - MAX_LOG_TAIL_BYTES;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    let tail = &s[start..];
    // Prefer starting on a whole line, as long as that doesn't eat most of the tail.
    match tail.find('\n') {
        Some(nl) if nl + 1 < tail.len() && nl < MAX_LOG_TAIL_BYTES / 8 => {
            tail[nl + 1..].to_string()
        }
        _ => tail.to_string(),
    }
}

/// The `logTail` text for a terminal failure: the actionable message plus the
/// kopia stderr tail (when present), capped. Deterministic given the failure —
/// no timestamps — so a re-patch of the same outcome cannot churn status.
pub(super) fn failure_log_tail(failure: &FailureBlock) -> String {
    match failure.stderr_tail.as_deref() {
        Some(stderr) if !stderr.is_empty() => {
            capped_tail(&format!("{}\n{}", failure.message, stderr))
        }
        _ => capped_tail(&failure.message),
    }
}
