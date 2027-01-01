//! [`MoverError`] classification: the kopia error class each failure maps to,
//! and the retry hint derived from it. The nested failure-domain enums
//! ([`SpecError`], [`RestoreError`], [`VerifyError`], [`ReplicationError`],
//! [`ServerRunError`]) classify themselves here too, each with its own exhaustive `match`, so a new
//! variant at EITHER level cannot compile until it is classified.

use kopiur_kopia::KopiaErrorClass;

use super::{MoverError, ReplicationError, RestoreError, ServerRunError, SpecError, VerifyError};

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
            MoverError::Spec(e) => e.kopia_class(),
            MoverError::Restore(e) => e.kopia_class(),
            MoverError::Verify(e) => e.kopia_class(),
            MoverError::Replication(e) => e.kopia_class(),
            MoverError::Server(e) => e.kopia_class(),
            MoverError::CredentialStagingDir { .. }
            | MoverError::CredentialWrite { .. }
            | MoverError::ReadyMarkerWrite { .. }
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
            | MoverError::SeedPasswordMissing { .. } => KopiaErrorClass::Unknown,
        }
    }

    /// Whether the operator should retry the same operation (delegates to the
    /// class's own hint).
    pub fn retry_recommended(&self) -> bool {
        self.kopia_class().is_retryable()
    }
}

impl SpecError {
    /// The kopia error class of a spec-loading failure: always
    /// [`KopiaErrorClass::Unknown`] (non-retryable) — a missing or malformed spec
    /// is config, and re-running the same pod reads the same spec. Exhaustive
    /// `match`, no `_ =>`.
    pub fn kopia_class(&self) -> KopiaErrorClass {
        match self {
            SpecError::WorkSpecPathMissing
            | SpecError::WorkSpecRead { .. }
            | SpecError::WorkSpecParse { .. }
            | SpecError::ServerSpecPathMissing
            | SpecError::ServerSpecRead { .. }
            | SpecError::ServerSpecParse { .. } => KopiaErrorClass::Unknown,
        }
    }
}

impl RestoreError {
    /// The kopia error class of a mover-side restore failure: always
    /// [`KopiaErrorClass::Unknown`] (non-retryable) — the selector, selection, or
    /// target is wrong, and the same Job would fail the same way. Exhaustive
    /// `match`, no `_ =>`.
    pub fn kopia_class(&self) -> KopiaErrorClass {
        match self {
            RestoreError::RestoreNoSnapshot { .. }
            | RestoreError::RestoreNoVisibleSnapshot { .. }
            | RestoreError::RestoreAsOfInvalid { .. }
            | RestoreError::RestorePathsMissing { .. }
            | RestoreError::PartialRestoreInvalid { .. }
            | RestoreError::RestoreTargetDir { .. }
            | RestoreError::RestoreTargetSymlink { .. } => KopiaErrorClass::Unknown,
        }
    }
}

impl VerifyError {
    /// The kopia error class of a mover-side verification failure: always
    /// [`KopiaErrorClass::Unknown`] (non-retryable). Exhaustive `match`, no `_ =>`.
    pub fn kopia_class(&self) -> KopiaErrorClass {
        match self {
            VerifyError::VerifyNoSnapshot { .. }
            | VerifyError::VerifyNoVisibleSnapshot { .. }
            | VerifyError::ScratchNotWritable { .. }
            | VerifyError::SuccessExprFalse { .. }
            | VerifyError::SuccessExprEval { .. } => KopiaErrorClass::Unknown,
        }
    }
}

impl ReplicationError {
    /// The kopia error class of a mover-side replication failure: always
    /// [`KopiaErrorClass::Unknown`] — the operator does not re-run the same pod;
    /// the next scheduled/retried run converges (the messages say so).
    /// Exhaustive `match`, no `_ =>`.
    pub fn kopia_class(&self) -> KopiaErrorClass {
        match self {
            ReplicationError::DestPasswordMissing { .. }
            | ReplicationError::RetentionNotPinned { .. }
            | ReplicationError::MigrateIncomplete { .. }
            | ReplicationError::CopyCrSyncIncomplete { .. }
            | ReplicationError::ReplicationCrList { .. }
            | ReplicationError::PruneIncomplete { .. } => KopiaErrorClass::Unknown,
        }
    }
}

impl ServerRunError {
    /// The class kopia's own refusal would have had, so the controller gives the same
    /// advice whether the mover or kopia noticed. None is retryable: each needs a change
    /// to the repository, the server or the installation. Exhaustive `match`, no `_ =>`.
    pub fn kopia_class(&self) -> KopiaErrorClass {
        match self {
            ServerRunError::OperationNeedsStorage { .. }
            | ServerRunError::SettingNeedsStorage { .. } => KopiaErrorClass::UnsupportedOnServer,
            ServerRunError::CaBundleInvalid(_) | ServerRunError::CaFileNotInEnvironment { .. } => {
                KopiaErrorClass::ServerCertificateUntrusted
            }
            ServerRunError::DeletesRefused { .. } => KopiaErrorClass::ServerAccessDenied,
            ServerRunError::ReadOnlyRepository { .. } | ServerRunError::CaFileWrite { .. } => {
                KopiaErrorClass::Unknown
            }
        }
    }
}
