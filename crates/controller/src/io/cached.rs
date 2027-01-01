//! Reflector-store-backed **point reads** for the hot launch/gating paths
//! (#382 M2), replacing per-reconcile GETs of objects the process already
//! watches (`SnapshotPolicy`, `Repository`, `ClusterRepository`).
//!
//! The one rule (design rule R1): a store **hit** is served from cache; a store
//! **miss** — or an unset/not-yet-synced store — falls through to a live
//! `get_opt`. A miss is always live-confirmed, so a stale NEGATIVE ("object
//! missing" read off a cold cache) is impossible by construction. Staleness of
//! a HIT is the ordinary level-triggered-reconciler kind, corrected by the
//! watch event that follows.
//!
//! The `*_synced` flags are flipped from the owning reconcile
//! ([`Context::mark_config_synced`] and friends) — NEVER by a spawned
//! `wait_until_ready()`, which races the Controller applier's own getter on
//! kube-rs's single-waker `DelayedInit` and can hang forever (see the
//! `publish_store` doc comment in `crate::controllers`).
//!
//! **Deletion/finalizer/breaker paths must not use this module** (audit C7):
//! they stay on the live originals ([`super::resolve_repository_ref`],
//! `crate::snapshot`'s `resolve_recipe`) so a mass-deletion ack drain or a
//! finalizer decision never acts on a cached annotation/spec. Each `_cached`
//! fn's doc comment names the paths that must keep the live original.

use std::sync::Arc;

use kube::Api;
use kube::runtime::reflector::ObjectRef;

use kopiur_api::common::RepositoryRef;
use kopiur_api::repository::AnyRepository;
use kopiur_api::{ClusterRepository, Repository, SnapshotPolicy};

use crate::context::Context;
use crate::error::{Error, Result};

use super::repo::{
    RepoLookup, ResolvedRepository, check_access, repo_lookup, resolve_backend_ca,
    resolved_from_cluster, resolved_from_namespaced,
};

mod kernel;
mod server_access;
mod snapshots;
mod tenancy;
pub(crate) use kernel::fetch_cached;
pub use kernel::read_from_store;
pub use server_access::{ensure_policy_fits_repository, resolve_storage_repository_cached};
pub(crate) use snapshots::{ChildOwner, confirm_row_live, namespace_snapshots, snapshot_children};
pub use snapshots::{live_row_actionable, snapshot_matches};
pub use tenancy::{consumer_tenancy_refusal, ensure_consumer_tenancy};

/// Point-read a namespaced [`Repository`]: reflector-store hit when the store
/// is published+synced, live `get_opt` on miss/cold (R1 — never a stale
/// negative). `Ok(None)` therefore always means "confirmed absent live".
pub async fn fetch_repository(
    ctx: &Context,
    namespace: &str,
    name: &str,
) -> Result<Option<Arc<Repository>>> {
    let api = Api::namespaced(ctx.client.clone(), namespace);
    let oref = ObjectRef::new(name).within(namespace);
    fetch_cached(ctx.repo_store.get(), &ctx.repo_synced, oref, api).await
}

/// Point-read a cluster-scoped [`ClusterRepository`] — same R1 contract as
/// [`fetch_repository`]. In a NAMESPACED install the `crepo_store` cell is
/// never published, so every read falls through to the live API and the
/// Role-RBAC 403 surfaces exactly as before (never a silent "missing").
pub async fn fetch_cluster_repository(
    ctx: &Context,
    name: &str,
) -> Result<Option<Arc<ClusterRepository>>> {
    let api = Api::all(ctx.client.clone());
    fetch_cached(
        ctx.crepo_store.get(),
        &ctx.crepo_synced,
        ObjectRef::new(name),
        api,
    )
    .await
}

/// Point-read a [`SnapshotPolicy`] — same R1 contract as [`fetch_repository`].
pub async fn fetch_policy(
    ctx: &Context,
    namespace: &str,
    name: &str,
) -> Result<Option<Arc<SnapshotPolicy>>> {
    let api = Api::namespaced(ctx.client.clone(), namespace);
    let oref = ObjectRef::new(name).within(namespace);
    fetch_cached(ctx.config_store.get(), &ctx.config_synced, oref, api).await
}

/// Store-backed variant of [`super::resolve_repository_ref`] for the
/// **launch/pin/gating** callers only (#382 M2): the repository object comes
/// from the [`fetch_repository`]/[`fetch_cluster_repository`] kernel; the
/// `tls.caBundleRef` ConfigMap read inside stays LIVE (ConfigMaps are not
/// cached, and the bundle is inlined into the work spec).
///
/// **Must NOT be used by deletion/finalizer/breaker paths** (audit C7): the
/// Snapshot finalizer's `resolve_repo_for_deletion` (and anything else feeding
/// the mass-deletion breaker, e.g. the `mass_deletion_ack` annotation read)
/// keeps calling the live [`super::resolve_repository_ref`] — the ack-drain
/// trigger fires from the Snapshot controller's watch stream and would race
/// this reflector, regressing an ack release from immediate to minutes.
pub async fn resolve_repository_ref_cached(
    ctx: &Context,
    repo_ref: &RepositoryRef,
    default_ns: &str,
) -> Result<ResolvedRepository> {
    let operator_ns = ctx.operator_namespace.as_deref();
    match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { namespace, name } => {
            let repo = fetch_repository(ctx, &namespace, &name)
                .await?
                .ok_or_else(|| {
                    Error::MissingDependency(format!("Repository {namespace}/{name}"))
                })?;
            // One clone per reconcile: the builder wants an owned object (it
            // moves spec fields into the resolved surface).
            let repo = (*repo).clone();
            check_access(AnyRepository::from(&repo))?;
            let ca_bundle_pem = resolve_backend_ca(
                &ctx.client,
                &repo.spec.backend,
                Some(&namespace),
                operator_ns,
            )
            .await?;
            resolved_from_namespaced(repo, namespace, ca_bundle_pem)
        }
        RepoLookup::Cluster { name } => {
            let repo = fetch_cluster_repository(ctx, &name)
                .await?
                .ok_or_else(|| Error::MissingDependency(format!("ClusterRepository {name}")))?;
            let repo = (*repo).clone();
            check_access(AnyRepository::from(&repo))?;
            let ca_bundle_pem =
                resolve_backend_ca(&ctx.client, &repo.spec.backend, None, operator_ns).await?;
            resolved_from_cluster(repo, ca_bundle_pem)
        }
    }
}

/// Whether new work may be dispatched against a repository right now — the ONE
/// answer every launch-side consumer (Snapshot, Restore, Maintenance,
/// SnapshotPolicy retention/verification, RepositoryReplication,
/// SnapshotReplication, repository seeding) matches on before it creates a
/// mover Job (#689).
///
/// An enum, not a `bool`, so a suspended repository can never be silently
/// folded into "Ready" — the #689 bug: `suspend` leaves `status.phase`
/// untouched, so a phase-only gate kept launching backups against a suspended
/// `ClusterRepository`. Every caller matches it exhaustively and surfaces
/// [`RepositoryAvailability::Suspended`] with its own `RepositorySuspended`
/// reason ([`crate::consts::REPOSITORY_SUSPENDED_REASON`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryAvailability {
    /// Not suspended and accepting this kind of work: dispatch.
    Available,
    /// Not suspended, but not (yet) usable — still bootstrapping, unreachable,
    /// degraded, or failed. Wait for the repository's own reconcile.
    NotReady,
    /// `spec.suspend: true` on the `Repository`/`ClusterRepository`: a
    /// declarative pause of ALL new work against the repository. It wins over
    /// any phase. Held work resumes on its own once the repository is
    /// unsuspended.
    Suspended,
}

impl RepositoryAvailability {
    /// **Pure.** The single decision: `suspend` first (a suspended repository
    /// is paused whatever its phase says), then the caller's readiness verdict.
    pub fn decide(suspend: bool, accepts_work: bool) -> Self {
        match (suspend, accepts_work) {
            (true, _) => Self::Suspended,
            (false, true) => Self::Available,
            (false, false) => Self::NotReady,
        }
    }
}

/// **Pure.** The `Ready` condition `(reason, message)` a consumer should surface
/// when resolving one of its repository refs failed with `err`, or `None` when the
/// error is not about the reference itself (a transient API/kopia failure, which
/// the error policy's Event + requeue already report).
///
/// `role` names the ref (`"source repository"`). Issue #677: an object admitted
/// before its repository exists must SAY so on its status, not only in an Event —
/// `kubectl get`, Flux health checks and the console all read `Ready`.
/// Exhaustive over [`Error`] so a new variant must decide.
pub fn unresolved_repository_report(err: &Error, role: &str) -> Option<(&'static str, String)> {
    match err {
        Error::MissingDependency(what) => Some((
            crate::consts::MISSING_DEPENDENCY_REASON,
            format!(
                "{role} {what} does not exist yet; kopiur starts automatically once it is \
                 created. If the reference is a typo, fix it in the spec"
            ),
        )),
        Error::BlockedOnGrant(why) => Some((crate::consts::BLOCKED_ON_GRANT_REASON, why.clone())),
        Error::MissingCaBundle(why) => Some((
            crate::consts::MISSING_CA_BUNDLE_REASON,
            format!("{role}: {why}"),
        )),
        Error::ServerRepositoryRefused(e) => {
            Some((crate::consts::KOPIA_SERVER_REFUSED_REASON, e.to_string()))
        }
        // Both describe the referenced repository and clear only with an edit of it.
        Error::Route(_) | Error::RepositoryParked(_) => Some((
            crate::consts::REPOSITORY_ACCESS_INVALID_REASON,
            format!("{role}: {err}"),
        )),
        Error::Kube(_)
        | Error::Kopia(_)
        | Error::Validation(_)
        | Error::MissingRecordedIdentity(_)
        | Error::MissingSourcePvc(_)
        | Error::InheritSourceMissing(_)
        | Error::Serialization(_)
        | Error::BuildJob(_)
        | Error::InvalidSchedule(_)
        | Error::Invariant(_)
        | Error::WebhookSetup(_)
        | Error::WebhookCert(_)
        | Error::CatalogExpiryIncomplete { .. }
        | Error::SnapshotCleanupBlocked { .. }
        | Error::ChildRejected { .. } => None,
    }
}

/// The user-facing message for work held by a suspended repository. One
/// wording for every consumer so `kubectl describe` reads the same everywhere:
/// what (the repository is suspended), why (a pause, not a fault), and the fix
/// (unsuspend; the held work resumes on its own).
pub fn repository_suspended_message(repo_ref: &RepositoryRef, default_ns: &str) -> String {
    let key = kopiur_api::common::repo_key(repo_ref, default_ns);
    format!(
        "{key} is suspended (spec.suspend: true); this work waits and resumes \
         automatically once it is unsuspended. Fix: set spec.suspend: false on {key}"
    )
}

/// Store-backed launch-side availability gate (#382 M2, #689): `Available`
/// iff the repository is NOT suspended and its `status.phase == Ready`.
/// Accepted staleness bound: a consumer reconcile triggered by its own
/// Repository watch can read a stale phase/suspend from the Repository
/// controller's reflector — that heals at each gate's existing short requeue
/// backstop (15s for Snapshot/Restore/SnapshotPolicy, the not-ready requeue
/// for Maintenance/replication), so availability is never wedged, only
/// (rarely) delayed by one requeue.
///
/// **Must NOT be used by deletion/finalizer/breaker paths** (audit C7) — those
/// keep the live [`super::repository_ready`]/[`super::resolve_repository_ref`].
pub async fn repository_availability_cached(
    ctx: &Context,
    repo_ref: &RepositoryRef,
    default_ns: &str,
) -> Result<RepositoryAvailability> {
    let ready = kopiur_api::RepositoryPhase::Ready;
    match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { namespace, name } => {
            let repo = fetch_repository(ctx, &namespace, &name)
                .await?
                .ok_or_else(|| {
                    Error::MissingDependency(format!("Repository {namespace}/{name}"))
                })?;
            Ok(RepositoryAvailability::decide(
                repo.spec.suspend,
                repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&ready),
            ))
        }
        RepoLookup::Cluster { name } => {
            let repo = fetch_cluster_repository(ctx, &name)
                .await?
                .ok_or_else(|| Error::MissingDependency(format!("ClusterRepository {name}")))?;
            Ok(RepositoryAvailability::decide(
                repo.spec.suspend,
                repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&ready),
            ))
        }
    }
}

/// Store-backed read of where a repository's movers run
/// (`ClusterRepository.spec.execution.mode`). A namespaced `Repository` has no
/// such field and is always [`kopiur_api::ExecutionMode::InNamespace`], with no
/// lookup. Same store-then-live contract as [`repository_availability_cached`].
pub async fn repository_execution_cached(
    ctx: &Context,
    repo_ref: &RepositoryRef,
    default_ns: &str,
) -> Result<kopiur_api::ExecutionMode> {
    match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { .. } => Ok(kopiur_api::ExecutionMode::InNamespace),
        RepoLookup::Cluster { name } => {
            let repo = fetch_cluster_repository(ctx, &name)
                .await?
                .ok_or_else(|| Error::MissingDependency(format!("ClusterRepository {name}")))?;
            Ok(repo.spec.execution.map(|e| e.mode).unwrap_or_default())
        }
    }
}

/// Store-backed MAINTENANCE gate (issue #413, #689): whether the target
/// repository accepts maintenance now. Suspension wins — a suspended
/// repository runs no maintenance, including an externally-authored
/// `Maintenance` CR (which the repository's own suspend branch cannot reach).
/// Otherwise per [`crate::health::maintenance_may_proceed`] — keyed on
/// bootstrapped-before + degradation cause, NOT strictly `phase == Ready` like
/// [`repository_availability_cached`]. Maintenance is the one consumer
/// deliberately EXEMPT from the #345 breaker's `Ready`-only gate, because for
/// an index-blob-bloated repository maintenance is the cure and withholding it
/// is a deadlock.
///
/// The Maintenance G7 gate is the sole consumer, and it is a launch-side gate
/// (#382 M2 charter), so no live twin exists. Same staleness bound and same
/// `MissingDependency` shape as [`repository_availability_cached`].
pub async fn repository_maintainable_cached(
    ctx: &Context,
    repo_ref: &RepositoryRef,
    default_ns: &str,
) -> Result<RepositoryAvailability> {
    match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { namespace, name } => {
            let repo = fetch_repository(ctx, &namespace, &name)
                .await?
                .ok_or_else(|| {
                    Error::MissingDependency(format!("Repository {namespace}/{name}"))
                })?;
            let status = repo.status.as_ref();
            Ok(RepositoryAvailability::decide(
                repo.spec.suspend,
                crate::health::maintenance_may_proceed(
                    status.and_then(|s| s.phase.as_ref()),
                    AnyRepository::from(&*repo).bootstrapped(),
                    status.map(|s| s.conditions.as_slice()).unwrap_or(&[]),
                ),
            ))
        }
        RepoLookup::Cluster { name } => {
            let repo = fetch_cluster_repository(ctx, &name)
                .await?
                .ok_or_else(|| Error::MissingDependency(format!("ClusterRepository {name}")))?;
            let status = repo.status.as_ref();
            Ok(RepositoryAvailability::decide(
                repo.spec.suspend,
                crate::health::maintenance_may_proceed(
                    status.and_then(|s| s.phase.as_ref()),
                    AnyRepository::from(&*repo).bootstrapped(),
                    status.map(|s| s.conditions.as_slice()).unwrap_or(&[]),
                ),
            ))
        }
    }
}

#[cfg(test)]
mod tests;
