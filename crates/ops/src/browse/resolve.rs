//! Resolves a `Snapshot` to the repository, credentials, and image a browse
//! session needs: which kopia snapshot to read, which repository holds it, and
//! where (and with which Secrets) a session pod may run. The decisions are pure
//! functions over the fetched CRs; the IO fns just fetch and delegate.

mod ca;
mod creds;
mod handle;

pub use ca::*;
pub use creds::*;
pub use handle::*;

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryKind;
use kopiur_api::repository::AnyRepository;
use kube::Api;
use kube::ResourceExt;

use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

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
    /// The RESOLVED PEM content of the CA bundle the backend refers to
    /// (`None` when it declares none). Resolved once at target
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
            let r = get_repository(ctx, &repo_ns, &rref.name).await?;
            let handle = RepoHandle::open(AnyRepository::from(&r))?;
            // A namespaced Repository never projects: its Secrets sit beside it.
            (handle, false)
        }
        RepositoryKind::ClusterRepository => {
            let r = get_cluster_repository(ctx, &rref.name).await?;
            let allowed = r
                .spec
                .credential_projection
                .as_ref()
                .is_some_and(|p| p.allowed);
            let handle = RepoHandle::open(AnyRepository::from(&r))?;
            (handle, allowed)
        }
    };

    let ca_bundle_pem = resolve_ca_bundle(ctx, &repo, operator_namespace).await?;
    let session_namespace = match transport {
        SessionTransport::Pod => {
            let site = RepoSite {
                kind: repo.kind,
                name: repo.name.clone(),
                namespace: repo.namespace.clone(),
                execution: repo.execution,
            };
            session_namespace_for(ctx, &site, &ns, operator_namespace).await?
        }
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
    repo: &RepoSite,
    snapshot_namespace: &str,
    operator_namespace: &OperatorNamespace,
) -> Result<String, OpsError> {
    match repo.is_central() {
        false => Ok(snapshot_namespace.to_string()),
        true => match known_operator_namespace(operator_namespace) {
            Some(ns) => Ok(ns.to_string()),
            None => discover_operator_namespace(ctx, &repo.name, "its browse sessions").await,
        },
    }
}

/// **Pure.** Whether `repo`'s browse sessions run in the operator namespace.
pub fn central_session(repo: &RepoHandle) -> bool {
    is_central(repo.kind, repo.execution)
}

/// Fetch where an explicitly-named repository's sessions run (the
/// `session end --repository` path). A namespaced `Repository` is looked up in
/// the context's namespace.
pub async fn resolve_repo(
    ctx: &OpsCtx,
    kind: RepositoryKind,
    name: &str,
) -> Result<RepoSite, OpsError> {
    match kind {
        RepositoryKind::Repository => {
            let r = get_repository(ctx, &ctx.namespace, name).await?;
            Ok(RepoSite::of(AnyRepository::from(&r)))
        }
        RepositoryKind::ClusterRepository => {
            let r = get_cluster_repository(ctx, name).await?;
            Ok(RepoSite::of(AnyRepository::from(&r)))
        }
    }
}

#[cfg(test)]
mod tests;
