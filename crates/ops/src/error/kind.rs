//! [`OpsErrorKind`]: the coarse class of an [`OpsError`], for status-code
//! mapping and retry decisions.

use super::OpsError;

/// Coarse class of a failure, for HTTP status mapping and retry decisions.
/// The CLI never needs this (it prints the message); a server does — the
/// message text is for humans, this is for the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpsErrorKind {
    /// RBAC refused the caller (403).
    Forbidden,
    /// The named object, path, or catalog entry does not exist (404).
    NotFound,
    /// The kopiur CRDs are missing from the cluster — an install problem, not
    /// a request problem.
    KindNotInstalled,
    /// An admission webhook rejected the object.
    Admission,
    /// The request cannot be satisfied as stated because the cluster's shape
    /// conflicts with it (cross-namespace reference, ambiguous target).
    Conflict,
    /// The caller's input is malformed or names something invalid (400).
    Invalid,
    /// A dependency (the API server, the session pod, kopia) failed or was
    /// unreachable — usually retryable.
    Upstream,
    /// A bounded wait expired; the work itself may still be running.
    Timeout,
    /// A kopiur bug: serialization failures and output we cannot interpret.
    Internal,
}

impl OpsError {
    /// This failure's coarse class. Exhaustive — a new variant must pick a
    /// kind here before it compiles, so no failure can reach a server without
    /// a deliberate status-code decision.
    pub fn kind(&self) -> OpsErrorKind {
        match self {
            OpsError::Forbidden { .. } => OpsErrorKind::Forbidden,
            OpsError::NotFound { .. }
            | OpsError::SnapshotMissingInRepo { .. }
            | OpsError::PathNotFound { .. } => OpsErrorKind::NotFound,
            OpsError::KindNotInstalled { .. } => OpsErrorKind::KindNotInstalled,
            OpsError::AdmissionDenied { .. } => OpsErrorKind::Admission,
            OpsError::RepoOutsideSessionNamespace { .. }
            | OpsError::CredsOutsideSessionNamespace { .. }
            | OpsError::ClusterRepoSecretNamespaceMissing { .. }
            | OpsError::AmbiguousTarget { .. } => OpsErrorKind::Conflict,
            OpsError::SelectorMatchedNothing { .. }
            | OpsError::PolicyInvalid { .. }
            | OpsError::UnknownPolicyRepository { .. }
            | OpsError::InvalidPath { .. }
            | OpsError::IsADirectory { .. }
            | OpsError::NotADirectory { .. }
            | OpsError::NotAFile { .. }
            | OpsError::SnapshotNotBrowsable { .. }
            | OpsError::RepositoryUnopenable(_)
            | OpsError::ServerRunsMaintenance(_)
            | OpsError::RepositoryUnderivable { .. } => OpsErrorKind::Invalid,
            OpsError::WaitTimeout { .. } | OpsError::SessionNotReady { .. } => {
                OpsErrorKind::Timeout
            }
            OpsError::Api { .. }
            | OpsError::SessionExec { .. }
            | OpsError::SessionPodFailed { .. }
            | OpsError::SessionCredsMissing { .. }
            | OpsError::SessionCredsRefused { .. }
            | OpsError::MoverImageUnresolvable { .. }
            | OpsError::OperatorNamespaceUnresolvable { .. }
            | OpsError::CaBundleUnresolvable { .. }
            | OpsError::GoneWhileWaiting { .. } => OpsErrorKind::Upstream,
            OpsError::Serialization { .. }
            | OpsError::UnexpectedKopiaOutput { .. }
            | OpsError::StreamIo { .. } => OpsErrorKind::Internal,
        }
    }
}
