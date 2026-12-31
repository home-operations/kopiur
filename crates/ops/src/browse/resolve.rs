//! Resolves a `Snapshot` to the repository, credentials, and image a browse
//! session needs: which kopia snapshot to read, which repository holds it, and
//! where (and with which Secrets) a session pod may run. The decisions are pure
//! functions over the fetched CRs; the IO fns just fetch and delegate.

mod ca;
mod creds;

pub use ca::*;
pub use creds::*;

use kopiur_api::backend::Backend;
use kopiur_api::common::{Encryption, MoverDefaults, RepositoryKind};
use kopiur_api::repository::{AnyRepository, RepositoryRoute};
use kopiur_api::{ClusterRepository, Repository, Snapshot};
use kopiur_mover::repo_meta::KopiaServerUnsupported;
use kube::Api;
use kube::ResourceExt;

use crate::ctx::OpsCtx;
use crate::error::{OpsError, UnopenableRepository, classify_kube};

/// Everything the browse data-plane needs about one repository: identity (for
/// the session Job's name/labels/owner), backend + encryption (for the work
/// spec and credentials), and which namespace the repository itself lives in
/// (`None` for the cluster-scoped kind).
pub struct RepoHandle {
    /// Which repository CRD kind this is.
    pub kind: RepositoryKind,
    /// The repository object's name.
    pub name: String,
    /// Its UID (the session Job's ownerReference, so cluster GC reaps sessions
    /// with the repository).
    pub uid: String,
    /// The repository's own namespace (`None` for `ClusterRepository`).
    pub namespace: Option<String>,
    /// Where the repository's movers run (`ClusterRepository.spec.execution`).
    /// Always `InNamespace` for a namespaced `Repository`, which has no such
    /// field.
    pub execution: kopiur_api::ExecutionMode,
    /// The storage backend.
    pub backend: Backend,
    /// The encryption (password Secret) settings.
    pub encryption: Encryption,
    /// The repository's `moverDefaults`. A browse session deliberately applies
    /// none of the placement/resource/security layers (it is an interactive
    /// read-only pod on the hardened baseline), and it takes only
    /// **`podAnnotations`** from this — a mesh sidecar that never exits would
    /// keep the session Job alive past its TTL.
    ///
    /// `podLabels` are deliberately NOT applied, and the asymmetry is the
    /// point: the canonical `podLabels` value is a Kueue
    /// `kueue.x-k8s.io/queue-name`, which would park a human's interactive
    /// browse session behind the nightly backup queue — the same reason
    /// `kopiur_controller::pool` keeps `BrowseSession` out of the repository
    /// concurrency pool.
    pub mover_defaults: Option<MoverDefaults>,
}

/// A fully-resolved browse target: the kopia snapshot id plus its repository.
pub struct BrowseTarget {
    /// The Snapshot CR name (for messages).
    pub snapshot: String,
    /// The namespace the Snapshot lives in.
    pub namespace: String,
    /// The namespace the session pod runs in ([`session_namespace_for`]): the
    /// Snapshot's own, or the operator namespace for a `ClusterRepository`
    /// with `execution.mode: Central`.
    pub session_namespace: String,
    /// The kopia snapshot manifest id pinned in the Snapshot's status.
    pub kopia_snapshot_id: String,
    /// The repository holding the snapshot.
    pub repo: RepoHandle,
    /// The RESOLVED PEM content of the backend's `tls.caBundleRef` ConfigMap
    /// (`None` when the backend declares none). Resolved once at target
    /// resolution ([`resolve_ca_bundle`]) and carried here so both transports'
    /// work-spec builders stay pure.
    pub ca_bundle_pem: Option<String>,
    /// Whether the operator may copy a credential Secret from another
    /// namespace for the session ([`session_creds`]).
    pub projection: SessionProjection,
}

/// Extract the kopia snapshot id a Snapshot pins in status, or say exactly why
/// there is none. Pure.
pub fn kopia_id_of(snap: &Snapshot) -> Result<String, OpsError> {
    let name = snap.name_any();
    match snap.status.as_ref().and_then(|s| s.snapshot.as_ref()) {
        Some(info) if !info.kopia_snapshot_id.is_empty() => Ok(info.kopia_snapshot_id.clone()),
        _ => {
            let phase = snap
                .status
                .as_ref()
                .and_then(|s| s.phase.as_ref())
                .map(|p| format!("phase is {}", serde_json::json!(p).as_str().unwrap_or("?")))
                .unwrap_or_else(|| "it has no status yet".to_string());
            Err(OpsError::SnapshotNotBrowsable {
                name,
                reason: format!("{phase} and no kopia snapshot id is recorded"),
            })
        }
    }
}

/// Resolve `snapshot_name` in `namespace` into a [`BrowseTarget`], discovering
/// the operator's namespace from the cluster if a `ClusterRepository`'s CA
/// bundle turns out to need it.
///
/// The `kubectl kopiur` entry point: a CLI has no pod of its own to read
/// `KOPIUR_NAMESPACE` from, so it always pays for the fail-closed
/// controller-Deployment lookup. A server that already knows the operator's
/// namespace calls [`resolve_with`] instead.
pub async fn resolve(
    ctx: &OpsCtx,
    namespace: &str,
    snapshot_name: &str,
    transport: SessionTransport,
) -> Result<BrowseTarget, OpsError> {
    resolve_with(
        ctx,
        namespace,
        snapshot_name,
        &OperatorNamespace::DiscoverFromControllerDeployment,
        transport,
    )
    .await
}

/// How the resolved snapshot will be read. It decides whether the session's
/// namespace is worth finding out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTransport {
    /// Through a session pod in the cluster.
    Pod,
    /// By a kopia process on the caller's machine (`--local`). No session pod
    /// exists, so nothing is looked up to place one: a Central repository's
    /// session namespace would otherwise cost a cluster-wide Deployment LIST
    /// that a `--local` caller may not be allowed to make.
    Local,
}

/// Resolve `snapshot_name` in `namespace` into a [`BrowseTarget`]: fetch the
/// Snapshot, derive its repository via the shared
/// [`kopiur_api::snapshot::repository_ref_for`] rule, then fetch the
/// Repository/ClusterRepository for backend + credentials.
///
/// `operator_namespace` is threaded straight through to [`resolve_ca_bundle`],
/// the only step that consults it (and only for a `ClusterRepository` whose
/// backend declares a `tls.caBundleRef`). It is a parameter rather than a
/// constant because the two front ends know different things: `kopiur-ui` runs
/// inside the operator's install and is told its own namespace by the chart, so
/// it passes [`OperatorNamespace::Known`] and skips a cluster-wide Deployment
/// LIST that the human it impersonates may well not be allowed to perform.
pub async fn resolve_with(
    ctx: &OpsCtx,
    namespace: &str,
    snapshot_name: &str,
    operator_namespace: &OperatorNamespace,
    transport: SessionTransport,
) -> Result<BrowseTarget, OpsError> {
    let ns = namespace.to_string();
    let snaps: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &ns);
    let snap = snaps.get(snapshot_name).await.map_err(|e| {
        classify_kube(
            "get",
            "Snapshot",
            "snapshots",
            Some(&ns),
            Some(snapshot_name),
            e,
        )
    })?;
    let kopia_snapshot_id = kopia_id_of(&snap)?;
    let rref = kopiur_api::snapshot::repository_ref_for(&snap).ok_or_else(|| {
        OpsError::RepositoryUnderivable {
            snapshot: snapshot_name.to_string(),
        }
    })?;

    // Exhaustive over the repository kinds (ADR §5.5): a new kind must decide
    // its fetch + namespace story here before it compiles.
    let (repo, allowed) = match rref.kind {
        RepositoryKind::Repository => {
            // An absent ref namespace means "the Snapshot's own namespace".
            let repo_ns = rref.namespace.clone().unwrap_or_else(|| ns.clone());
            // The session Job lives in the SNAPSHOT's namespace and is owned
            // by the Repository — a cross-namespace ownerReference is invalid
            // (Kubernetes GC treats the owner as missing and reaps the Job
            // mid-read). Refuse up front with the --local escape hatch.
            if repo_ns != ns {
                return Err(OpsError::RepoOutsideSessionNamespace {
                    repo: format!("Repository/{}", rref.name),
                    repo_namespace: repo_ns,
                    session_namespace: ns,
                });
            }
            let api: Api<Repository> = Api::namespaced(ctx.client.clone(), &repo_ns);
            let r = api.get(&rref.name).await.map_err(|e| {
                classify_kube(
                    "get",
                    "Repository",
                    "repositories",
                    Some(&repo_ns),
                    Some(&rref.name),
                    e,
                )
            })?;
            let handle = RepoHandle {
                kind: RepositoryKind::Repository,
                name: r.name_any(),
                uid: r.uid().unwrap_or_default(),
                namespace: Some(repo_ns),
                execution: kopiur_api::ExecutionMode::InNamespace,
                backend: r.spec.backend.clone(),
                encryption: direct_encryption(AnyRepository::from(&r))?,
                mover_defaults: r.spec.mover_defaults.clone(),
            };
            // A namespaced Repository never projects: its Secrets sit beside it.
            (handle, false)
        }
        RepositoryKind::ClusterRepository => {
            let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
            let r = api.get(&rref.name).await.map_err(|e| {
                classify_kube(
                    "get",
                    "ClusterRepository",
                    "clusterrepositories",
                    None,
                    Some(&rref.name),
                    e,
                )
            })?;
            let allowed = r
                .spec
                .credential_projection
                .as_ref()
                .is_some_and(|p| p.allowed);
            let handle = RepoHandle {
                kind: RepositoryKind::ClusterRepository,
                name: r.name_any(),
                uid: r.uid().unwrap_or_default(),
                namespace: None,
                execution: r
                    .spec
                    .execution
                    .as_ref()
                    .map(|e| e.mode)
                    .unwrap_or_default(),
                backend: r.spec.backend.clone(),
                encryption: direct_encryption(AnyRepository::from(&r))?,
                mover_defaults: r.spec.mover_defaults.clone(),
            };
            (handle, allowed)
        }
    };

    let ca_bundle_pem = resolve_ca_bundle(ctx, &repo, operator_namespace).await?;
    let session_namespace = match transport {
        SessionTransport::Pod => session_namespace_for(ctx, &repo, &ns, operator_namespace).await?,
        // Never used: there is no session.
        SessionTransport::Local => ns.clone(),
    };
    Ok(BrowseTarget {
        snapshot: snapshot_name.to_string(),
        namespace: ns,
        session_namespace,
        kopia_snapshot_id,
        repo,
        ca_bundle_pem,
        projection: SessionProjection {
            allowed,
            opted_in: snapshot_opted_in(&snap),
        },
    })
}

/// The repository password reference a session opens the storage with. A
/// repository behind a kopia server has none, and sessions cannot log in to one
/// yet.
fn direct_encryption(repo: AnyRepository<'_>) -> Result<Encryption, OpsError> {
    match repo.route() {
        Ok(RepositoryRoute::Direct(direct)) => Ok(direct.encryption().clone()),
        Ok(RepositoryRoute::Server(_)) => {
            Err(UnopenableRepository::from(KopiaServerUnsupported).into())
        }
        Err(source) => Err(UnopenableRepository::Spec {
            repository: repo.name_any(),
            source,
        }
        .into()),
    }
}

/// The namespace a browse session of `repo` runs in.
///
/// A session pod reads only the repository, so it does not have to run beside
/// the Snapshot. For a `ClusterRepository` with `execution.mode: Central` it
/// runs in the operator namespace, where that repository keeps its
/// credentials: no Secret is then copied into the Snapshot's namespace. The
/// caller creates the session Job and execs into its pod as themselves, so
/// browsing such a repository needs their own access to the operator
/// namespace. Every other repository's session runs in `snapshot_namespace`.
pub async fn session_namespace_for(
    ctx: &OpsCtx,
    repo: &RepoHandle,
    snapshot_namespace: &str,
    operator_namespace: &OperatorNamespace,
) -> Result<String, OpsError> {
    match central_session(repo) {
        false => Ok(snapshot_namespace.to_string()),
        true => match known_operator_namespace(operator_namespace) {
            Some(ns) => Ok(ns.to_string()),
            None => discover_operator_namespace(ctx, &repo.name, "its browse sessions").await,
        },
    }
}

/// **Pure.** Whether `repo`'s browse sessions run in the operator namespace.
/// Exhaustive over the repository kind and the execution mode.
pub fn central_session(repo: &RepoHandle) -> bool {
    match (repo.kind, repo.execution) {
        (RepositoryKind::ClusterRepository, kopiur_api::ExecutionMode::Central) => true,
        (RepositoryKind::ClusterRepository, kopiur_api::ExecutionMode::InNamespace)
        | (RepositoryKind::Repository, _) => false,
    }
}

/// Fetch just the [`RepoHandle`] for an explicitly-named repository (the
/// `session end --repository` path). A namespaced `Repository` is looked up in
/// the context's namespace.
pub async fn resolve_repo(
    ctx: &OpsCtx,
    kind: RepositoryKind,
    name: &str,
) -> Result<RepoHandle, OpsError> {
    match kind {
        RepositoryKind::Repository => {
            let ns = ctx.namespace.clone();
            let api: Api<Repository> = Api::namespaced(ctx.client.clone(), &ns);
            let r = api.get(name).await.map_err(|e| {
                classify_kube(
                    "get",
                    "Repository",
                    "repositories",
                    Some(&ns),
                    Some(name),
                    e,
                )
            })?;
            Ok(RepoHandle {
                kind,
                name: r.name_any(),
                uid: r.uid().unwrap_or_default(),
                namespace: Some(ns),
                execution: kopiur_api::ExecutionMode::InNamespace,
                backend: r.spec.backend.clone(),
                encryption: direct_encryption(AnyRepository::from(&r))?,
                mover_defaults: r.spec.mover_defaults.clone(),
            })
        }
        RepositoryKind::ClusterRepository => {
            let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
            let r = api.get(name).await.map_err(|e| {
                classify_kube(
                    "get",
                    "ClusterRepository",
                    "clusterrepositories",
                    None,
                    Some(name),
                    e,
                )
            })?;
            Ok(RepoHandle {
                kind,
                name: r.name_any(),
                uid: r.uid().unwrap_or_default(),
                namespace: None,
                execution: r
                    .spec
                    .execution
                    .as_ref()
                    .map(|e| e.mode)
                    .unwrap_or_default(),
                backend: r.spec.backend.clone(),
                encryption: direct_encryption(AnyRepository::from(&r))?,
                mover_defaults: r.spec.mover_defaults.clone(),
            })
        }
    }
}

#[cfg(test)]
mod tests;
