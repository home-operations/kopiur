//! Resolving a consumer's [`RepositoryRef`] to the normalized
//! [`ResolvedRepository`] surface, from either repository kind.

use super::*;
use crate::server_access::ServerRefusal;
use kopiur_api::validate::RepositoryUnusable;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use kopiur_api::backend::Backend;
use kopiur_api::common::{
    CatalogBounds, DeletionProtectionSpec, Encryption, IdentityDefaults, NamespaceDeletePolicy,
    RepositoryKind, RepositoryMode, RepositoryRef, ScheduleDefaults,
};
use kopiur_api::repository::{AnyRepository, DirectAccess, RepositoryRoute};
use kopiur_api::{ClusterRepository, Repository, validate};

/// The repository surface a backup/restore/maintenance run needs, resolved from
/// either a namespaced [`Repository`] or a cluster-scoped [`ClusterRepository`].
///
/// Both CRDs expose the same `backend`/`encryption` shape; the reconcilers only
/// need those two fields to connect to kopia, so we normalize once at resolution
/// time. The discriminated [`RepositoryKind`] is `match`ed exhaustively in
/// [`resolve_repository_ref`] (ADR §5.5) — a future variant cannot compile until
/// it is handled here.
#[derive(Debug, Clone)]
pub struct ResolvedRepository {
    /// Which CRD kind this repository actually resolved to. Typed (not the
    /// `owner_ref.kind` string) so [`ResolvedRepository::repository_ref`] can
    /// rebuild a `RepositoryRef` by exhaustive `match` rather than by parsing
    /// a string with a fallback.
    pub kind: RepositoryKind,
    /// The repository's storage backend (normalized from either CRD).
    pub backend: Backend,
    /// `spec.encryption`: the password kopia decrypts the storage with. Absent for a
    /// repository behind a kopia server. For the password a mover needs, whichever it
    /// is, ask [`Self::route`] for its credentials.
    pub encryption: Option<Encryption>,
    /// The repository's own namespace (`Some` for a namespaced [`Repository`],
    /// `None` for a cluster-scoped [`ClusterRepository`]). Used as the *source*
    /// namespace fallback when a credential Secret reference omits one.
    pub repo_namespace: Option<String>,
    /// The repository's `moverDefaults` — the base for every mover it spawns
    /// (security context, pod security context, resources, cache, node placement,
    /// Job TTL), merged field-wise under each run's `mover` (ADR-0004 §1/§2).
    pub mover_defaults: Option<MoverDefaults>,
    /// The repository's `identityDefaults` (CEL `*Expr`), applied when a
    /// consumer doesn't override its identity (ADR-0004 §5; M5 gave the
    /// namespaced `Repository` the same field the cluster-scoped kind has had
    /// since M1).
    pub identity_defaults: Option<IdentityDefaults>,
    /// The repository's `scheduleDefaults` (e.g. `timezone`), inherited at
    /// reconcile time by consumers that don't set their own equivalent field —
    /// verification, replication, and maintenance schedules today (GitHub #174
    /// item 3). Resolved via [`kopiur_api::common::resolve_tz_with_default`], NOT
    /// admission-pinned.
    pub schedule_defaults: Option<ScheduleDefaults>,
    /// The repository's namespace-deletion cascade policy (ADR-0005 §5): `Orphan`
    /// (keep history) or `Delete` (cascade). Consulted by the `Snapshot` finalizer
    /// when the owning namespace is terminating.
    pub on_namespace_delete: NamespaceDeletePolicy,
    /// The `ClusterRepository`-owner credential-projection allow gate
    /// (`credentialProjection.allowed`, ADR-0005 §8). `false` for a namespaced
    /// `Repository` (which has no such gate — projection there is a same-namespace
    /// no-op, so the owner gate is irrelevant).
    pub credential_projection_allowed: bool,
    /// The repository's access mode (`ReadWrite`/`ReadOnly`, ADR-0005 §11). A
    /// `ReadOnly` repo refuses backup Jobs and maintenance (restores allowed); the
    /// `Snapshot` reconciler gates on [`RepositoryMode::allows_writes`].
    pub mode: RepositoryMode,
    /// An `OwnerReference` to the repository CR itself. The namespace-deletion
    /// cascade runs its `SnapshotDelete` Job *outside* the terminating namespace
    /// (ADR-0005 §5), where the deleting `Snapshot` cannot own it (cross-namespace
    /// owner references are invalid) — the repository, which outlives the
    /// namespace, owns the Job instead so GC still reaps it.
    pub owner_ref: OwnerReference,
    /// The repository's mass-deletion breaker config
    /// (`spec.deletionProtection`), cloned verbatim from either repo kind.
    /// `None` → the breaker's default threshold applies
    /// (`kopiur_api::consts::effective_mass_deletion_threshold`).
    pub deletion_protection: Option<DeletionProtectionSpec>,
    /// The repository's mover-Job concurrency pool (`spec.concurrency`), cloned
    /// verbatim from either repo kind. `None` → uncapped
    /// (`kopiur_api::consts::effective_max_concurrent_jobs` collapses an absent
    /// block, an absent field and an explicit `0` to the same `None`).
    ///
    /// Resolved HERE, beside [`Self::deletion_protection`], rather than at each
    /// gate site: the pool is a property of the REPOSITORY, and both repository
    /// kinds must feed the same gate through the same field or a
    /// `ClusterRepository`'s cap would silently not apply.
    pub concurrency: Option<kopiur_api::common::ConcurrencySpec>,
    /// Where this repository's consumers' backup movers run
    /// (`ClusterRepository.spec.execution.mode`). A namespaced `Repository` has
    /// no such field and is always [`ExecutionMode::InNamespace`]: its
    /// credentials live with its consumers, so there is nothing to keep out of
    /// their namespace.
    pub execution: kopiur_api::ExecutionMode,
    /// The RAW value of [`crate::consts::ALLOW_MASS_DELETION_ANNOTATION`] from
    /// the repository's `metadata.annotations`, if present. Deliberately
    /// unparsed here: parsing/clamping the RFC3339 ack (and rejecting a
    /// malformed value loudly rather than silently disarming the breaker) is
    /// the consumer's job (M4's breaker evaluation), not this resolver's.
    pub mass_deletion_ack: Option<String>,
    /// The repository's `spec.catalog` bounds (`CatalogBounds`), cloned verbatim
    /// from either repo kind. Carries `catalog.adoption`, the middle link of the
    /// policy → repo → constant adoption-policy chain the `SnapshotPolicy`
    /// reconciler resolves via
    /// [`kopiur_api::common::effective_adoption`](kopiur_api::common::effective_adoption)
    /// before running auto-adoption (M6). `None` → no catalog config, so
    /// adoption falls through to the policy's own `spec.adoption` (else the
    /// default).
    pub catalog: Option<CatalogBounds>,
    /// The RESOLVED content of the backend's `tls.caBundleRef` ConfigMap (a PEM
    /// CA bundle), read live at resolution time by [`resolve_backend_ca`];
    /// `None` when the backend declares none. Resolved HERE — not at each
    /// work-spec build site — so no mover-spawning path can forget it: the
    /// projection ([`kopiur_mover::repo_meta::backend_to_repository_connect`])
    /// requires the value as a parameter, and this field is the single source.
    pub ca_bundle_pem: Option<String>,
    /// The kopia repository id the operator recorded (`status.uniqueId`), so a
    /// mover can tell whether it is really connected to that repository. `None`
    /// before the first bootstrap.
    pub unique_id: Option<String>,
    /// The kopia server refused the last connect, or was refused. Always `None` for
    /// direct storage.
    pub refused: Option<ServerRefusal>,
}

impl ResolvedRepository {
    /// How kopia reaches this repository, which also decides the name its
    /// snapshots are recorded under.
    pub fn route(&self) -> Result<RepositoryRoute> {
        Ok(RepositoryRoute::resolve(
            self.backend.split(),
            self.encryption.as_ref(),
        )?)
    }

    /// The storage behind this repository, for work that cannot go through a kopia
    /// server. Whoever needs it resolves with
    /// [`resolve_storage_repository_cached`](crate::io::resolve_storage_repository_cached),
    /// which refuses a server and tells the user, so a server here is a bug.
    pub fn direct(&self) -> Result<DirectAccess> {
        match self.route()? {
            RepositoryRoute::Direct(direct) => Ok(direct),
            RepositoryRoute::Server(server) => Err(Error::Invariant(format!(
                "work that needs the storage was given the kopia server {}",
                server.url()
            ))),
        }
    }

    /// The **normalized** [`RepositoryRef`] naming the repository this actually
    /// resolved to: a namespaced `Repository` carries its effective namespace
    /// explicitly, a `ClusterRepository` carries none. Identical to running the
    /// consumer's spec ref through
    /// [`kopiur_api::common::normalized_repository_ref`] against the namespace
    /// the resolution used — but derived from the RESOLUTION, so a caller
    /// cannot accidentally key off a raw spec ref whose `namespace` is `None`.
    ///
    /// This is the input every per-repository *identity* keys off:
    /// [`crate::naming::pinned_repo_key`] and, through it,
    /// [`crate::naming::repo_label`] — the value of the
    /// [`kopiur_api::consts::REPO_POOL_LABEL`] concurrency-pool label. A
    /// denormalized ref there would hash `repository:/name` and split one
    /// repository's pool in two, so every pool-label site goes through here.
    ///
    /// Exhaustive over [`RepositoryKind`].
    pub fn repository_ref(&self) -> RepositoryRef {
        match self.kind {
            RepositoryKind::Repository => RepositoryRef {
                kind: RepositoryKind::Repository,
                name: self.owner_ref.name.clone(),
                namespace: self.repo_namespace.clone(),
            },
            RepositoryKind::ClusterRepository => RepositoryRef {
                kind: RepositoryKind::ClusterRepository,
                name: self.owner_ref.name.clone(),
                namespace: None,
            },
        }
    }
}

/// Which API a [`RepositoryRef`] resolves against, derived purely from `kind`.
///
/// Extracting this from the IO lets the namespaced-vs-cluster decision be
/// unit-tested without a cluster. It is the regression guard for the class of
/// bug where a `kind: ClusterRepository` ref silently fell through to a
/// namespaced `Repository` lookup and produced `missing dependency: Repository
/// <ns>/<name>` for cluster-backed `SnapshotPolicy`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoLookup {
    /// Namespaced `Repository` get in `namespace`.
    Namespaced {
        /// Namespace to perform the `Repository` get in.
        namespace: String,
        /// Name of the `Repository` to get.
        name: String,
    },
    /// Cluster-scoped `ClusterRepository` get (`Api::all`).
    Cluster {
        /// Name of the `ClusterRepository` to get.
        name: String,
    },
}

/// Pure mapping from a consumer's [`RepositoryRef`] (+ the default namespace to
/// use when the ref omits one) to the API lookup it implies. Exhaustive over
/// [`RepositoryKind`] (ADR §5.5): a new variant cannot compile until handled.
///
/// ```
/// use kopiur_controller::io::{repo_lookup, RepoLookup};
/// use kopiur_api::common::{RepositoryKind, RepositoryRef};
///
/// // A namespaced ref with no explicit namespace falls back to `default_ns`.
/// let r = RepositoryRef { kind: RepositoryKind::Repository, name: "nas".into(), namespace: None };
/// assert_eq!(
///     repo_lookup(&r, "billing"),
///     RepoLookup::Namespaced { namespace: "billing".into(), name: "nas".into() },
/// );
///
/// // A ClusterRepository ref ignores any namespace and resolves cluster-wide.
/// let c = RepositoryRef {
///     kind: RepositoryKind::ClusterRepository,
///     name: "shared".into(),
///     namespace: Some("ignored".into()),
/// };
/// assert_eq!(repo_lookup(&c, "billing"), RepoLookup::Cluster { name: "shared".into() });
/// ```
pub fn repo_lookup(repo_ref: &RepositoryRef, default_ns: &str) -> RepoLookup {
    match repo_ref.kind {
        RepositoryKind::Repository => RepoLookup::Namespaced {
            namespace: repo_ref
                .namespace
                .as_deref()
                .unwrap_or(default_ns)
                .to_string(),
            name: repo_ref.name.clone(),
        },
        // Cluster-scoped: `ref.namespace` is forbidden (webhook-enforced) and
        // deliberately ignored here.
        RepositoryKind::ClusterRepository => RepoLookup::Cluster {
            name: repo_ref.name.clone(),
        },
    }
}

/// Resolve a consumer CR's [`RepositoryRef`] to its backend + encryption,
/// honoring `kind` via [`repo_lookup`]:
///
/// - [`RepositoryKind::Repository`]: namespaced lookup, cross-namespace allowed
///   via `ref.namespace` (defaulting to `default_ns`, usually the consumer's
///   namespace).
/// - [`RepositoryKind::ClusterRepository`]: cluster-scoped lookup (`Api::all`).
///
/// `operator_ns` is the operator's own namespace (`ctx.operator_namespace`),
/// used only to resolve a `ClusterRepository`'s `tls.caBundleRef` ConfigMap
/// (see [`resolve_backend_ca`] for the namespace rule).
pub async fn resolve_repository_ref(
    client: &kube::Client,
    repo_ref: &RepositoryRef,
    default_ns: &str,
    operator_ns: Option<&str>,
) -> Result<ResolvedRepository> {
    match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { namespace, name } => {
            let api: Api<Repository> = Api::namespaced(client.clone(), &namespace);
            let repo = api.get_opt(&name).await?.ok_or_else(|| {
                Error::MissingDependency(format!("Repository {namespace}/{name}"))
            })?;
            check_access(AnyRepository::from(&repo))?;
            let ca_bundle_pem =
                resolve_backend_ca(client, &repo.spec.backend, Some(&namespace), operator_ns)
                    .await?;
            resolved_from_namespaced(repo, namespace, ca_bundle_pem)
        }
        RepoLookup::Cluster { name } => {
            let api: Api<ClusterRepository> = Api::all(client.clone());
            let repo = api
                .get_opt(&name)
                .await?
                .ok_or_else(|| Error::MissingDependency(format!("ClusterRepository {name}")))?;
            check_access(AnyRepository::from(&repo))?;
            let ca_bundle_pem =
                resolve_backend_ca(client, &repo.spec.backend, None, operator_ns).await?;
            resolved_from_cluster(repo, ca_bundle_pem)
        }
    }
}

/// Whether anything may be started against `repo` as it is stored: its spec says how to
/// reach it, and `status.uniqueId` agrees.
///
/// The repository's own reconciler parks a repository that fails this, but leaves its
/// phase alone, so it can still say `Ready`. Every consumer therefore checks here, where
/// each of them resolves its repository.
///
/// An acknowledged new URL of a kopia server is not enough: the repository's own connect
/// there goes first, so that a backup, a restore or a delete never is the first to try.
///
/// The resolvers ask before they read the CA bundle as well: a `ConfigMap` that is not
/// there is worth waiting for, and would hide that this repository needs an edit.
pub(crate) fn check_access(repo: AnyRepository<'_>) -> Result<()> {
    match validate::validate_repository_use(repo) {
        Ok(_) => Ok(()),
        Err(RepositoryUnusable::Route(e)) => Err(e.into()),
        Err(RepositoryUnusable::Refused(e)) => Err(Error::RepositoryParked(e)),
    }
}

/// **Pure projection.** Normalize a fetched namespaced [`Repository`] (+ its
/// already-resolved CA bundle PEM) into the [`ResolvedRepository`] surface.
/// Shared by the live resolver ([`resolve_repository_ref`]) and the
/// store-backed one ([`crate::io::resolve_repository_ref_cached`]) so the two can
/// never drift on which spec fields flow through.
pub(crate) fn resolved_from_namespaced(
    repo: Repository,
    namespace: String,
    ca_bundle_pem: Option<String>,
) -> Result<ResolvedRepository> {
    check_access(AnyRepository::from(&repo))?;
    let owner_ref = crate::io::owner_ref_for(&repo, "Repository")?;
    let mass_deletion_ack = mass_deletion_ack(&repo);
    let unique_id = repo.status.as_ref().and_then(|s| s.unique_id.clone());
    let refused = ServerRefusal::reported_in(AnyRepository::from(&repo).conditions());
    Ok(ResolvedRepository {
        kind: RepositoryKind::Repository,
        repo_namespace: Some(namespace),
        backend: repo.spec.backend,
        encryption: repo.spec.encryption,
        mover_defaults: repo.spec.mover_defaults,
        identity_defaults: repo.spec.identity_defaults,
        schedule_defaults: repo.spec.schedule_defaults,
        on_namespace_delete: repo.spec.on_namespace_delete,
        // A namespaced Repository has no owner-side projection gate: its
        // credential Secret co-resides with the consumer, so projection is a
        // same-namespace no-op. Treat the gate as not-applicable (false).
        credential_projection_allowed: false,
        mode: repo.spec.mode,
        owner_ref,
        deletion_protection: repo.spec.deletion_protection,
        concurrency: repo.spec.concurrency,
        execution: kopiur_api::ExecutionMode::InNamespace,
        mass_deletion_ack,
        catalog: repo.spec.catalog,
        ca_bundle_pem,
        unique_id,
        refused,
    })
}

/// **Pure projection.** Normalize a fetched [`ClusterRepository`] into the
/// [`ResolvedRepository`] surface — the cluster-scoped peer of
/// [`resolved_from_namespaced`], shared by the live and store-backed resolvers.
pub(crate) fn resolved_from_cluster(
    repo: ClusterRepository,
    ca_bundle_pem: Option<String>,
) -> Result<ResolvedRepository> {
    check_access(AnyRepository::from(&repo))?;
    let owner_ref = crate::io::owner_ref_for(&repo, "ClusterRepository")?;
    let mass_deletion_ack = mass_deletion_ack(&repo);
    let unique_id = repo.status.as_ref().and_then(|s| s.unique_id.clone());
    let refused = ServerRefusal::reported_in(AnyRepository::from(&repo).conditions());
    Ok(ResolvedRepository {
        kind: RepositoryKind::ClusterRepository,
        repo_namespace: None,
        backend: repo.spec.backend,
        encryption: repo.spec.encryption,
        mover_defaults: repo.spec.mover_defaults,
        identity_defaults: repo.spec.identity_defaults,
        schedule_defaults: repo.spec.schedule_defaults,
        on_namespace_delete: repo.spec.on_namespace_delete,
        credential_projection_allowed: repo
            .spec
            .credential_projection
            .map(|p| p.allowed)
            .unwrap_or(false),
        mode: repo.spec.mode,
        owner_ref,
        deletion_protection: repo.spec.deletion_protection,
        concurrency: repo.spec.concurrency,
        execution: repo.spec.execution.map(|e| e.mode).unwrap_or_default(),
        mass_deletion_ack,
        catalog: repo.spec.catalog,
        ca_bundle_pem,
        unique_id,
        refused,
    })
}

/// The RAW [`crate::consts::ALLOW_MASS_DELETION_ANNOTATION`] value from a
/// repository object's `metadata.annotations`, shared by both repo kinds so
/// the resolver's two arms don't duplicate the lookup.
fn mass_deletion_ack<K: kube::Resource>(repo: &K) -> Option<String> {
    repo.meta()
        .annotations
        .as_ref()?
        .get(crate::consts::ALLOW_MASS_DELETION_ANNOTATION)
        .cloned()
}
