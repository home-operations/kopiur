//! [`MoverError`] classification: the kopia error class each failure maps to,
//! and the retry hint derived from it.

use kopiur_kopia::KopiaErrorClass;

use super::MoverError;

impl MoverError {
    /// The kopia error class this failure maps to — what
    /// [`FailureBlock`](crate::status::FailureBlock) persists and the
    /// controller keys retry decisions on. Exhaustive `match`, no `_ =>`
    /// (ADR §5.5): a new variant cannot compile until it is classified.
    ///
    /// Kopia/bootstrap failures delegate to the real class. Everything else is
    /// environmental/config — re-running the same pod will not help — so it
    /// maps to [`KopiaErrorClass::Unknown`] (non-retryable), matching how
    /// [`KopiaError::Spawn`](kopiur_kopia::KopiaError::Spawn) is treated.
    pub fn kopia_class(&self) -> KopiaErrorClass {
        match self {
            MoverError::Kopia { source, .. } | MoverError::SnapshotIdGone { source, .. } => {
                source.class()
            }
            MoverError::BootstrapFailed { class, .. } => *class,
            MoverError::WorkSpecPathMissing
            | MoverError::WorkSpecRead { .. }
            | MoverError::WorkSpecParse { .. }
            | MoverError::ServerSpecPathMissing
            | MoverError::ServerSpecRead { .. }
            | MoverError::ServerSpecParse { .. }
            | MoverError::CredentialStagingDir { .. }
            | MoverError::CredentialWrite { .. }
            | MoverError::ReadyMarkerWrite { .. }
            | MoverError::VerifyNoSnapshot { .. }
            | MoverError::RestoreNoSnapshot { .. }
            | MoverError::RestoreAsOfInvalid { .. }
            | MoverError::RestorePathsMissing { .. }
            | MoverError::PartialRestoreInvalid { .. }
            | MoverError::RestoreTargetDir { .. }
            | MoverError::RestoreTargetSymlink { .. }
            | MoverError::ScratchNotWritable { .. }
            // A failed dump command / unresolvable pod is the user's config, not a
            // transient fault: re-running the same Job re-runs the same command.
            | MoverError::StreamPodResolve { .. }
            | MoverError::StreamExecFailed { .. }
            | MoverError::SuccessExprFalse { .. }
            | MoverError::SuccessExprEval { .. }
            | MoverError::KubeClient { .. }
            | MoverError::StatusPatch { .. }
            | MoverError::StatusRead { .. }
            | MoverError::ResultSerialize { .. }
            | MoverError::ResultConfigMapPatch { .. }
            | MoverError::Telemetry(_)
            | MoverError::BatchDeleteIncomplete { .. }
            | MoverError::DestPasswordMissing { .. }
            | MoverError::SeedPasswordMissing { .. }
            | MoverError::MigrateIncomplete { .. }
            | MoverError::CopyCrSyncIncomplete { .. }
            | MoverError::ReplicationCrList { .. }
            | MoverError::PruneIncomplete { .. } => KopiaErrorClass::Unknown,
        }
    }

    /// Whether the operator should retry the same operation (delegates to the
    /// class's own hint).
    pub fn retry_recommended(&self) -> bool {
        self.kopia_class().is_retryable()
    }
}
