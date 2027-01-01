//! What a browse session needs to know about a repository: where its sessions
//! run ([`RepoSite`]), and how one opens it ([`RepoHandle`]).

use kopiur_api::backend::Backend;
use kopiur_api::common::{MoverDefaults, RepositoryKind, RepositoryMode};
use kopiur_api::creds::{CredsSecretRef, KOPIA_PASSWORD_ENV};
use kopiur_api::repository::{AnyRepository, RepositoryRoute};
use kopiur_api::{ClusterRepository, ExecutionMode, Repository, validate};
use kube::Api;

use crate::ctx::OpsCtx;
use crate::error::{OpsError, UnopenableRepository, classify_kube};

/// Where a repository's browse sessions are found. Enough to end one, so a
/// repository that cannot be opened does not keep its session alive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSite {
    /// Which repository CRD kind this is.
    pub kind: RepositoryKind,
    /// The repository object's name.
    pub name: String,
    /// The repository's own namespace (`None` for `ClusterRepository`).
    pub namespace: Option<String>,
    /// Where the repository's movers run; see [`RepoHandle::execution`].
    pub execution: ExecutionMode,
}

impl RepoSite {
    /// **Pure.** The site of `repo`.
    pub fn of(repo: AnyRepository<'_>) -> Self {
        Self {
            kind: repo.kind(),
            name: repo.name_any(),
            namespace: repo.namespace().map(str::to_string),
            execution: execution_of(repo),
        }
    }

    /// **Pure.** Whether the repository's sessions run in the operator namespace.
    pub fn is_central(&self) -> bool {
        is_central(self.kind, self.execution)
    }
}

/// Exhaustive over the repository kind and the execution mode.
pub(super) fn is_central(kind: RepositoryKind, execution: ExecutionMode) -> bool {
    match (kind, execution) {
        (RepositoryKind::ClusterRepository, ExecutionMode::Central) => true,
        (RepositoryKind::ClusterRepository, ExecutionMode::InNamespace)
        | (RepositoryKind::Repository, _) => false,
    }
}

/// Everything the browse data-plane needs about one repository: identity (for
/// the session Job's name/labels/owner), how kopia opens it (for the work spec
/// and credentials), and which namespace the repository itself lives in (`None`
/// for the cluster-scoped kind).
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
    pub execution: ExecutionMode,
    /// The backend as written, for the volume to mount and the ServiceAccount to
    /// run as.
    pub backend: Backend,
    /// How kopia opens the repository, and with which password.
    pub route: RepositoryRoute,
    /// `spec.mode`. A kopia server does not refuse writes on a read-only
    /// connection, so the session has to be told.
    pub mode: RepositoryMode,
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

impl RepoHandle {
    /// **Pure.** The handle for `repo`, or why a session cannot open it. Asks the same as
    /// the controller does before a backup ([`validate::validate_repository_use`]), since
    /// opening it sends a password to the address in its spec.
    pub fn open(repo: AnyRepository<'_>) -> Result<Self, OpsError> {
        let RepoSite {
            kind,
            name,
            namespace,
            execution,
        } = RepoSite::of(repo);
        let route = validate::validate_repository_use(repo).map_err(|source| {
            UnopenableRepository::Spec {
                repository: name.clone(),
                source,
            }
        })?;
        Ok(Self {
            kind,
            name,
            uid: repo.meta().uid.clone().unwrap_or_default(),
            namespace,
            execution,
            backend: repo.spec_backend().clone(),
            route,
            mode: repo.mode(),
            mover_defaults: match repo {
                AnyRepository::Namespaced(r) => r.spec.mover_defaults.clone(),
                AnyRepository::Cluster(r) => r.spec.mover_defaults.clone(),
            },
        })
    }

    /// The Secrets `--local` reads, password first, each with the namespace it is in.
    ///
    /// The caller's own rights may reach every namespace, and whoever edits a namespaced
    /// `Repository` chooses the kopia server its password goes to. So behind a server only
    /// the `Repository`'s own namespace counts, whichever one the reference names. Its
    /// movers read the Secret there as well.
    pub fn credential_refs(&self) -> Vec<CredsSecretRef> {
        let own = self.namespace.as_deref();
        let mut refs = self.route.credentials().secret_refs(own);
        match (self.kind, &self.route) {
            (RepositoryKind::Repository, RepositoryRoute::Server(_)) => {
                for r in &mut refs {
                    r.namespace = self.namespace.clone();
                }
            }
            (RepositoryKind::Repository, RepositoryRoute::Direct(_))
            | (RepositoryKind::ClusterRepository, _) => {}
        }
        refs
    }

    /// The key of the password in its Secret, when it is not already
    /// `KOPIA_PASSWORD`. Loading a Secret's keys as variables cannot rename one, so
    /// this key has to be mapped explicitly (#725).
    pub fn remapped_password_key(&self) -> Option<&str> {
        Some(self.route.credentials().password_key()).filter(|key| *key != KOPIA_PASSWORD_ENV)
    }
}

/// `spec.execution.mode`, which only a `ClusterRepository` has.
fn execution_of(repo: AnyRepository<'_>) -> ExecutionMode {
    match repo {
        AnyRepository::Namespaced(_) => ExecutionMode::InNamespace,
        AnyRepository::Cluster(r) => r
            .spec
            .execution
            .as_ref()
            .map(|e| e.mode)
            .unwrap_or_default(),
    }
}

/// Fetch the `Repository` `name` in `namespace`.
pub(crate) async fn get_repository(
    ctx: &OpsCtx,
    namespace: &str,
    name: &str,
) -> Result<Repository, OpsError> {
    let api: Api<Repository> = Api::namespaced(ctx.client.clone(), namespace);
    api.get(name).await.map_err(|e| {
        let ns = Some(namespace);
        classify_kube("get", "Repository", "repositories", ns, Some(name), e)
    })
}

/// Fetch the `ClusterRepository` `name`.
pub(crate) async fn get_cluster_repository(
    ctx: &OpsCtx,
    name: &str,
) -> Result<ClusterRepository, OpsError> {
    let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
    api.get(name).await.map_err(|e| {
        let (kind, plural) = ("ClusterRepository", "clusterrepositories");
        classify_kube("get", kind, plural, None, Some(name), e)
    })
}
