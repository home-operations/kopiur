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
use std::sync::atomic::Ordering;

use kube::api::ListParams;
use kube::runtime::reflector::ObjectRef;
use kube::{Api, ResourceExt};

use kopiur_api::common::RepositoryRef;
use kopiur_api::{ClusterRepository, Repository, Snapshot, SnapshotPolicy};

use crate::context::Context;
use crate::error::{Error, Result};

use super::repo::{
    RepoLookup, ResolvedRepository, repo_lookup, resolve_backend_ca, resolved_from_cluster,
    resolved_from_namespaced,
};

/// **Pure.** Whether a point read may consult the reflector store at all:
/// only when the store handle is `present` (published by `spawn_all`) AND its
/// reconcile-driven `synced` flag has flipped. Everything else — and every
/// store MISS even when this returns `true` — goes to the live API (R1: a
/// stale negative must be impossible).
pub fn read_from_store(present: bool, synced: bool) -> bool {
    present && synced
}

/// Point-read a namespaced [`Repository`]: reflector-store hit when the store
/// is published+synced, live `get_opt` on miss/cold (R1 — never a stale
/// negative). `Ok(None)` therefore always means "confirmed absent live".
pub async fn fetch_repository(
    ctx: &Context,
    namespace: &str,
    name: &str,
) -> Result<Option<Arc<Repository>>> {
    let store = ctx.repo_store.get();
    if read_from_store(store.is_some(), ctx.repo_synced.load(Ordering::Acquire))
        && let Some(hit) = store.and_then(|s| s.get(&ObjectRef::new(name).within(namespace)))
    {
        return Ok(Some(hit));
    }
    let api: Api<Repository> = Api::namespaced(ctx.client.clone(), namespace);
    Ok(api.get_opt(name).await?.map(Arc::new))
}

/// Point-read a cluster-scoped [`ClusterRepository`] — same R1 contract as
/// [`fetch_repository`]. In a NAMESPACED install the `crepo_store` cell is
/// never published, so every read falls through to the live API and the
/// Role-RBAC 403 surfaces exactly as before (never a silent "missing").
pub async fn fetch_cluster_repository(
    ctx: &Context,
    name: &str,
) -> Result<Option<Arc<ClusterRepository>>> {
    let store = ctx.crepo_store.get();
    if read_from_store(store.is_some(), ctx.crepo_synced.load(Ordering::Acquire))
        && let Some(hit) = store.and_then(|s| s.get(&ObjectRef::new(name)))
    {
        return Ok(Some(hit));
    }
    let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
    Ok(api.get_opt(name).await?.map(Arc::new))
}

/// Point-read a [`SnapshotPolicy`] — same R1 contract as [`fetch_repository`].
pub async fn fetch_policy(
    ctx: &Context,
    namespace: &str,
    name: &str,
) -> Result<Option<Arc<SnapshotPolicy>>> {
    let store = ctx.config_store.get();
    if read_from_store(store.is_some(), ctx.config_synced.load(Ordering::Acquire))
        && let Some(hit) = store.and_then(|s| s.get(&ObjectRef::new(name).within(namespace)))
    {
        return Ok(Some(hit));
    }
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), namespace);
    Ok(api.get_opt(name).await?.map(Arc::new))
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

/// **Pure.** The controller-side `ClusterRepository` tenancy decision for a
/// consumer in `consumer_ns`: `None` = permitted, `Some(message)` = refused with
/// an actionable what/why/fix message.
///
/// Evaluated by the SAME fail-closed shared validator the admission webhook uses
/// ([`kopiur_api::validate::validate_consumer_against_cluster_repo`]), so the two
/// enforcement points cannot disagree. `labels` are the consumer namespace's
/// labels (`None` = unresolved; a `Selector` gate then refuses).
pub fn consumer_tenancy_refusal(
    consumer_ns: &str,
    repo_name: &str,
    allowed: &kopiur_api::AllowedNamespaces,
    labels: Option<&std::collections::BTreeMap<String, String>>,
) -> Option<String> {
    kopiur_api::validate::validate_consumer_against_cluster_repo(
        consumer_ns,
        repo_name,
        allowed,
        labels,
    )
    .err()
    .map(|e| {
        format!(
            "{e}. Fix: an administrator adds namespace `{consumer_ns}` to \
             `spec.allowedNamespaces` of ClusterRepository `{repo_name}` (this object then \
             reconciles automatically), or point this object at a repository its namespace may \
             use"
        )
    })
}

/// Enforce a `ClusterRepository`'s `allowedNamespaces` gate for a CONSUMER in
/// `consumer_ns` before any work is done against the repository (issue #677).
///
/// The admission webhook is the first enforcement point, but it ADMITS a consumer
/// whose `ClusterRepository` does not exist yet (GitOps apply order must not be
/// enforced at admission), so there was no gate to evaluate then. This is the
/// second enforcement point that makes admitting safe: a tenant cannot pre-create
/// a consumer for a repository name and inherit access when an administrator later
/// creates a `ClusterRepository` that does not allow its namespace. It also means
/// narrowing `allowedNamespaces` stops new work for consumers it no longer admits.
///
/// - A namespaced `Repository` ref is not gated (same as admission).
/// - Repository absent → [`Error::MissingDependency`] (the caller's usual park).
/// - Refused → [`Error::BlockedOnGrant`]: the grant is an administrator's edit of
///   the watched `ClusterRepository`, so the edit re-enqueues this consumer.
///
/// Launch-side only — deletion/finalizer paths must NOT call this: tearing down
/// data a consumer already owns never needs (and must never be blocked by) a
/// grant it may since have lost.
pub async fn ensure_consumer_tenancy(
    ctx: &Context,
    repo_ref: &RepositoryRef,
    consumer_ns: &str,
) -> Result<()> {
    use kopiur_api::AllowedNamespaces;
    use kopiur_api::common::RepositoryKind;
    match repo_ref.kind {
        RepositoryKind::Repository => Ok(()),
        RepositoryKind::ClusterRepository => {
            let name = &repo_ref.name;
            let repo = fetch_cluster_repository(ctx, name)
                .await?
                .ok_or_else(|| Error::MissingDependency(format!("ClusterRepository {name}")))?;
            // Labels only matter to a Selector gate; never let a Namespace read
            // block a List/All gate.
            let labels = match &repo.spec.allowed_namespaces {
                AllowedNamespaces::Selector(_) => {
                    let nss: Api<k8s_openapi::api::core::v1::Namespace> =
                        Api::all(ctx.client.clone());
                    nss.get_opt(consumer_ns)
                        .await?
                        .map(|ns| ns.metadata.labels.unwrap_or_default())
                }
                AllowedNamespaces::List(_) | AllowedNamespaces::All(_) => None,
            };
            match consumer_tenancy_refusal(
                consumer_ns,
                name,
                &repo.spec.allowed_namespaces,
                labels.as_ref(),
            ) {
                None => Ok(()),
                Some(message) => Err(Error::BlockedOnGrant(message)),
            }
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
        | Error::CatalogExpiryIncomplete { .. } => None,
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
                    status.and_then(|s| s.unique_id.as_deref()),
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
                    status.and_then(|s| s.unique_id.as_deref()),
                    status.map(|s| s.conditions.as_slice()).unwrap_or(&[]),
                ),
            ))
        }
    }
}

/// **Pure** (#382 M3, audit C4). Whether a cached `Snapshot` row belongs to
/// the namespaced label population `namespace` + `label_key=label_value`.
///
/// The namespace check is NOT optional: the Snapshot reflector store is
/// install-scope-wide, so a label-only filter would merge another namespace's
/// same-named policy/schedule children into this owner's population — for the
/// retention path that means cross-namespace GFS math and cross-namespace
/// deletion. Every in-process filter that replaces a namespaced label-selector
/// LIST must go through this predicate (or reproduce both checks).
pub fn snapshot_matches(s: &Snapshot, namespace: &str, label_key: &str, label_value: &str) -> bool {
    s.namespace().as_deref() == Some(namespace)
        && s.labels().get(label_key).map(String::as_str) == Some(label_value)
}

/// Enumerate the `Snapshot` children in `namespace` carrying
/// `label_key=label_value`, served from the Snapshot reflector store when it
/// is published AND synced, else via today's live label-selector LIST (#382
/// M3 — this replaces the per-reconcile full-collection LISTs that were the
/// headline apiserver load).
///
/// - **R2**: an unset or not-yet-synced store is NEVER read as "no children"
///   — that would erase a policy's whole population from retention math (and
///   let a schedule's Forbid gate see "no active runs") on a cold cache. The
///   fallback is a live LIST, never a deferral.
/// - **C4**: the store path filters namespace AND label ([`snapshot_matches`]).
/// - **C8**: the store's `Arc` rows are filtered first; only matches are
///   deep-cloned.
///
/// Consumers that select rows for DESTRUCTION from this population must
/// live-verify each selected row first ([`confirm_row_live`], audit C2).
pub(crate) async fn snapshot_children(
    ctx: &Context,
    namespace: &str,
    label_key: &str,
    label_value: &str,
) -> Result<Vec<Snapshot>> {
    let store = ctx.snapshot_store.get();
    if read_from_store(store.is_some(), ctx.snapshot_synced.load(Ordering::Acquire))
        && let Some(store) = store
    {
        return Ok(store
            .state()
            .iter()
            .filter(|row| snapshot_matches(row.as_ref(), namespace, label_key, label_value))
            .map(|row| (**row).clone())
            .collect());
    }
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    let lp = ListParams::default().labels(&format!("{label_key}={label_value}"));
    Ok(api.list(&lp).await?.items)
}

/// Every `Snapshot` in `namespace`, whatever its labels: the reflector store
/// when published AND synced (namespace-filtered, C4), else a live LIST of the
/// namespace. Same cold-cache rule as [`snapshot_children`] (R2): an unsynced
/// store is never read as "no Snapshots" — a schedule's concurrency gate reads
/// this to find runs it did not start (#584), and an empty answer would let it
/// fire beside them.
pub(crate) async fn namespace_snapshots(ctx: &Context, namespace: &str) -> Result<Vec<Snapshot>> {
    let store = ctx.snapshot_store.get();
    if read_from_store(store.is_some(), ctx.snapshot_synced.load(Ordering::Acquire))
        && let Some(store) = store
    {
        return Ok(store
            .state()
            .iter()
            .filter(|row| row.namespace().as_deref() == Some(namespace))
            .map(|row| (**row).clone())
            .collect());
    }
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    Ok(api.list(&ListParams::default()).await?.items)
}

/// **Pure** (#382 M3, audits C2/C6): the trust-cache-for-selection /
/// verify-live-before-acting skip decision. A row selected from the reflector
/// store is actionable only if the LIVE read still finds it and it is not
/// already terminating:
///
/// - gone (`None`): a prune would 404-race a finished drain, and an adoption
///   CREATE would mint a phantom restore point for a snapshot whose CR
///   vanished (C6);
/// - terminating: its finalizer is already draining — re-deleting is noise,
///   and re-creating (adoption) would resurrect an id that is mid-expiry.
pub fn live_row_actionable(live: Option<&Snapshot>) -> bool {
    match live {
        Some(row) => row.metadata.deletion_timestamp.is_none(),
        None => false,
    }
}

/// Live-verify a store-derived selection before destruction or creation (#382
/// M3, audits C2/C6): one `get_opt` per SELECTED row (never per population
/// row), then the pure [`live_row_actionable`] decision. `Ok(false)` means
/// "skip this row" and has already been debug-logged.
pub(crate) async fn confirm_row_live(api: &Api<Snapshot>, name: &str) -> Result<bool> {
    let live = api.get_opt(name).await?;
    let actionable = live_row_actionable(live.as_ref());
    if !actionable {
        tracing::debug!(
            snapshot = %name,
            "skipping cache-selected row: gone or terminating on live read"
        );
    }
    Ok(actionable)
}

#[cfg(test)]
mod tests;
