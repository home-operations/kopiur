//! Which credential Secrets a session pod loads: the placement rule a backup's
//! mover follows (`kopiur_api::creds::creds_placement`), read for the session.

use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::creds::{CredsPlacement, creds_placement};
use kopiur_api::repository::RepositoryRoute;
use kopiur_api::{ExecutionMode, Snapshot, validate};

use super::{BrowseTarget, RepoHandle};
use crate::error::{OpsError, ProjectionBlock, UnopenableRepository};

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
    /// The Secret lives elsewhere and the snapshot's run did not opt into
    /// projection, so, as for that run's backup, the pod loads a Secret of the
    /// same name the user placed in the session's namespace themselves.
    SelfManaged {
        /// The Secret's name, here and at its source.
        name: String,
        /// Where the repository's original lives (`None` when the reference
        /// pins no namespace). Only for messages: nothing reads it there.
        source_namespace: Option<String>,
        /// Where the repository's movers run. Only for messages: under
        /// `Central` nothing is ever copied, so "enable projection" is not a
        /// fix to offer for a missing Secret.
        execution: ExecutionMode,
    },
}

impl SessionCreds {
    /// The name the pod's `envFrom` loads.
    pub fn env_from_name(&self) -> &str {
        match self {
            SessionCreds::Direct(name) => name,
            SessionCreds::Projected { copy_name, .. } => copy_name,
            SessionCreds::SelfManaged { name, .. } => name,
        }
    }
}

/// The credential Secrets the session Job `job_name` loads via `envFrom`,
/// placed by the rule a backup's mover follows ([`creds_placement`]), so a
/// Secret a backup of this namespace uses is one a session can use (#893):
///
/// - one in the session's namespace loads directly;
/// - one elsewhere, when the snapshot's run did not opt into projection (or the
///   repository runs Central, where nothing is ever copied), is self-managed:
///   the pod loads the same-named Secret the user placed in the session's
///   namespace;
/// - one elsewhere, when the run opted in and the `ClusterRepository` allows
///   it, is a copy the operator writes;
/// - one elsewhere, when the run opted in and the owner does not allow it, is
///   refused, naming the gate, as that run's backup was.
///
/// Pure: whether a self-managed Secret really exists is only learnt from the
/// pod (a session reads no Secrets), see the session wait.
pub fn session_creds(target: &BrowseTarget, job_name: &str) -> Result<Vec<SessionCreds>, OpsError> {
    let repo = &target.repo;
    let session_namespace = target.session_namespace.as_str();
    // A Central mover runs in the operator namespace, where a projected copy
    // could have no owner to be reaped with: the backup path turns projection
    // off there, and so does the session.
    // Decided by where the session RUNS ([`central_session`]), exactly as the
    // controller decides it by the mover's site: a namespaced `Repository`
    // never runs centrally, whatever its handle's `execution` says.
    let consumer_enabled = match super::central_session(repo) {
        false => target.projection.opted_in,
        true => false,
    };
    // Only a ClusterRepository's owner can allow a copy; a namespaced
    // Repository's gate is closed whatever `projection` says, as the
    // controller's resolved repository reports it.
    let owner_allowed = match repo.kind {
        RepositoryKind::Repository => false,
        RepositoryKind::ClusterRepository => target.projection.allowed,
    };
    // The pod runs beside the Snapshot, and a Repository of another namespace is refused
    // before this. Asked again here, where the Secrets are chosen.
    let reference = RepositoryRef {
        kind: repo.kind,
        name: repo.name.clone(),
        namespace: repo.namespace.clone(),
    };
    validate::validate_credentials_namespace(&reference, &repo.backend, session_namespace)
        .map_err(|source| UnopenableRepository::Spec {
            repository: repo.name.clone(),
            source: source.into(),
        })?;
    let refs = repo
        .route
        .credentials()
        .secret_refs(repo.namespace.as_deref());
    let mut creds = Vec::with_capacity(refs.len());
    // Indexed by the ref's position, as the operator's copies are, so a
    // same-namespace password beside a cross-namespace auth Secret still
    // names the copy `-creds-1`.
    for (idx, r) in refs.iter().enumerate() {
        let placement = creds_placement(
            r.namespace.as_deref(),
            session_namespace,
            consumer_enabled,
            owner_allowed,
        );
        creds.push(match placement {
            CredsPlacement::InPlace => SessionCreds::Direct(r.name.clone()),
            CredsPlacement::SelfManaged => SessionCreds::SelfManaged {
                name: r.name.clone(),
                source_namespace: r.namespace.clone(),
                execution: repo.execution,
            },
            CredsPlacement::Project { source_namespace } => SessionCreds::Projected {
                source_namespace: source_namespace.to_string(),
                source_name: r.name.clone(),
                copy_name: kopiur_api::creds::browse_session_copy_name(job_name, idx),
            },
            CredsPlacement::Deny { source_namespace } => {
                return Err(OpsError::CredsOutsideSessionNamespace {
                    secret: r.name.clone(),
                    secret_namespace: source_namespace.to_string(),
                    session_namespace: session_namespace.to_string(),
                    blocked_by: projection_block(repo),
                });
            }
            // Only reachable for a ClusterRepository reference that pins no
            // namespace (the webhook normally refuses this) on an opted-in run.
            CredsPlacement::UnresolvedSource => {
                return Err(OpsError::ClusterRepoSecretNamespaceMissing {
                    field: secret_namespace_field(&repo.route),
                    secret: r.name.clone(),
                    repository: repo.name.clone(),
                });
            }
        });
    }
    Ok(creds)
}

/// **Pure.** The field that pins a credential Secret's namespace, for the message
/// that asks for one.
pub fn secret_namespace_field(route: &RepositoryRoute) -> &'static str {
    match route {
        RepositoryRoute::Direct(_) => "secretRef.namespace",
        RepositoryRoute::Server(_) => "spec.backend.kopiaServer.login.passwordSecretRef.namespace",
    }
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

/// The gate that keeps the operator from copying a Secret an opted-in run
/// asked it to copy, for the refusal: the owner's allow, which a namespaced
/// `Repository` never grants (only a `ClusterRepository`'s Secrets are copied).
fn projection_block(repo: &RepoHandle) -> ProjectionBlock {
    match repo.kind {
        RepositoryKind::Repository => ProjectionBlock::NotAClusterRepository,
        RepositoryKind::ClusterRepository => ProjectionBlock::OwnerNotAllowed {
            repository: repo.name.clone(),
        },
    }
}
