//! Which credential Secrets a session pod loads, and the per-snapshot
//! projection gates (namespace opt-in, snapshot opt-in) that guard them.

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryKind;
use kopiur_api::creds::mover_creds_secret_refs;

use super::BrowseTarget;
use crate::error::{OpsError, ProjectionBlock};

/// Whether the operator may copy a credential Secret from another namespace into
/// a browse session's: the two gates a backup's projection passes, read off the
/// objects the session resolved. The operator re-checks both before it copies
/// anything; these only decide what the session Job asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionProjection {
    /// The `ClusterRepository`'s `spec.credentialProjection.allowed`. Always
    /// false for a namespaced `Repository`.
    pub allowed: bool,
    /// The browsed `Snapshot`'s pinned `status.resolved.credentialProjection`:
    /// whether the run that took it opted in. Absent reads as no.
    pub opted_in: bool,
}

/// One credential Secret a session pod loads via `envFrom`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCreds {
    /// The Secret is already in the session's namespace.
    Direct(String),
    /// The Secret lives elsewhere; the operator copies it to `copy_name` in the
    /// session's namespace for as long as the session Job exists.
    Projected {
        /// Where the original lives.
        source_namespace: String,
        /// The original's name.
        source_name: String,
        /// The copy the pod loads.
        copy_name: String,
    },
}

impl SessionCreds {
    /// The name the pod's `envFrom` loads.
    pub fn env_from_name(&self) -> &str {
        match self {
            SessionCreds::Direct(name) => name,
            SessionCreds::Projected { copy_name, .. } => copy_name,
        }
    }
}

/// The credential Secrets the session Job `job_name` loads via `envFrom`. One in
/// the session's namespace loads directly. One elsewhere is a copy the operator
/// writes, when the repository is a `ClusterRepository` that allows it and the
/// snapshot's run opted in, the same gates a backup passes; otherwise it is
/// refused, naming the gate. Pure.
pub fn session_creds(target: &BrowseTarget, job_name: &str) -> Result<Vec<SessionCreds>, OpsError> {
    let repo = &target.repo;
    let session_namespace = target.session_namespace.as_str();
    let refs = mover_creds_secret_refs(&repo.backend, &repo.encryption, repo.namespace.as_deref());
    let mut creds = Vec::with_capacity(refs.len());
    // Indexed by the ref's position, as the operator's copies are, so a
    // same-namespace password beside a cross-namespace auth Secret still
    // names the copy `-creds-1`.
    for (idx, r) in refs.into_iter().enumerate() {
        let source_namespace = match r.namespace {
            Some(ns) if ns == session_namespace => {
                creds.push(SessionCreds::Direct(r.name));
                continue;
            }
            Some(ns) => ns,
            // Only reachable for a ClusterRepository reference that pins no
            // namespace (the webhook normally refuses this).
            None => {
                return Err(OpsError::ClusterRepoSecretNamespaceMissing {
                    secret: r.name,
                    repository: repo.name.clone(),
                });
            }
        };
        if let Some(blocked_by) = projection_block(target) {
            return Err(OpsError::CredsOutsideSessionNamespace {
                secret: r.name,
                secret_namespace: source_namespace,
                session_namespace: session_namespace.to_string(),
                blocked_by,
            });
        }
        creds.push(SessionCreds::Projected {
            source_namespace,
            source_name: r.name,
            copy_name: kopiur_api::creds::browse_session_copy_name(job_name, idx),
        });
    }
    Ok(creds)
}

/// Whether the run that took `snap` opted into credential projection, from the
/// pin it wrote (`status.resolved.credentialProjection`). A snapshot with no pin
/// (it predates the field, or never ran) reads as no. Pure.
pub fn snapshot_opted_in(snap: &Snapshot) -> bool {
    snap.status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.credential_projection.as_ref())
        .is_some_and(|p| p.enabled)
}

/// The first gate that keeps the operator from copying a Secret for this
/// session, or `None` when it may.
pub(super) fn projection_block(target: &BrowseTarget) -> Option<ProjectionBlock> {
    match target.repo.kind {
        RepositoryKind::Repository => Some(ProjectionBlock::NotAClusterRepository),
        // A Central repository keeps its credentials in the operator
        // namespace. The session already runs there, so a Secret that is
        // somewhere else is a misplaced Secret, never one to copy.
        RepositoryKind::ClusterRepository
            if target.repo.execution == kopiur_api::ExecutionMode::Central =>
        {
            Some(ProjectionBlock::CentralExecution {
                repository: target.repo.name.clone(),
            })
        }
        RepositoryKind::ClusterRepository if !target.projection.allowed => {
            Some(ProjectionBlock::OwnerNotAllowed {
                repository: target.repo.name.clone(),
            })
        }
        RepositoryKind::ClusterRepository if !target.projection.opted_in => {
            Some(ProjectionBlock::ConsumerNotOptedIn {
                snapshot: target.snapshot.clone(),
            })
        }
        RepositoryKind::ClusterRepository => None,
    }
}
