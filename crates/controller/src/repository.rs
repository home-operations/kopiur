//! The `Repository` reconciler (ADR §3.1, §5.4).
//!
//! Responsibilities:
//! 1. Defensive re-validation (`api::validate`).
//! 2. Ensure the repo exists: connect, and create it if `create.enabled` — via a
//!    short-lived Job (ADR §5.4) so a controller restart never strands a kopia
//!    process. Set `status.phase`/`uniqueID`/`backend`/`storageStats`.
//! 3. Periodic catalog scan (`snapshot list`) materializing/expiring
//!    `origin: discovered` `Snapshot` CRs, bounded by `catalog.retain`, on the
//!    `catalog.refreshInterval` cadence (ADR §2.1; rules + pure planner in
//!    [`crate::catalog`]). A bare-path filesystem repo re-lists in-process; a
//!    mover-bootstrapped repo (object store / volume-backed filesystem) re-lists
//!    by recycling its finished bootstrap Job for a fresh result.
//!
//! The storage lifecycle itself — the mover-bootstrap state machine
//! (`bootstrap`), the in-process bare-path arm (`inprocess`), the catalog
//! scan and the status writers — is shared with the `ClusterRepository`
//! reconciler through `shared::RepoObject`; this module holds the
//! `Repository`-only parts (namespaced validation, the web-UI server, the
//! `RepoObject` impl) and is the home of that shared lifecycle.

use std::sync::Arc;
use std::time::Duration;

use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::common::{
    CatalogBounds, CreateBehavior, DeletionProtectionSpec, MoverDefaults, NamespaceDeletePolicy,
    PhaseLabel, RepositoryKind,
};
use kopiur_api::maintenance::RepositoryMaintenanceSpec;
use kopiur_api::repository::{
    AnyRepository, BootstrapSpec, RepositoryHealthSpec, RepositoryParameters, RepositoryRoute,
};
use kopiur_api::{Repository, RepositoryPhase, validate};

use crate::catalog;
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::health;
use crate::io;

pub(crate) mod bootstrap;
pub(crate) mod catalog_scan;
pub(crate) mod inprocess;
pub(crate) mod park;
pub(crate) mod shared;
pub(crate) mod status;

use shared::{CredsStep, RepoObject};

/// Logical bytes under management — one (saturating) home, in the mover, so the
/// controller's window fallback can never drift from the mover's full-listing value.
pub use kopiur_mover::bootstrap::logical_bytes_under_management;

/// Reconcile a `Repository`.
#[tracing::instrument(skip(repo, ctx), fields(kind = "Repository", namespace = %repo.namespace().unwrap_or_default(), name = %repo.name_any()))]
pub async fn reconcile(repo: Arc<Repository>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the Repository reflector completed its
    // initial LIST, so the `fetch_repository` point-read kernel may serve from
    // `ctx.repo_store` from here on — see `Context::mark_repo_synced`.
    ctx.mark_repo_synced();
    let start = std::time::Instant::now();
    // #887: a child the apiserver rejected is surfaced as a non-terminal
    // `Stalled=True`, and cleared once a pass applies it.
    let result = crate::io::surface_child_rejection_in_namespace(
        &ctx.client,
        repo.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&repo, &ctx)),
    )
    .await;
    ctx.metrics
        .record_reconcile("Repository", start.elapsed().as_secs_f64());
    status::record_status_metrics(repo.as_ref(), &ctx, result.is_ok()).await;
    result
}

async fn reconcile_inner(repo: &Repository, ctx: &Context) -> Result<Action> {
    if let Err(e) = validate::validate_repository_no_inline_retention(&repo.spec) {
        return Err(Error::Validation(e.to_string()));
    }
    // Before anything that could create the repository, touch its Maintenance or
    // start its web UI.
    if let Some(verdict) = park::park_verdict(repo.any()) {
        let api = repo.api(&ctx.client);
        return park::park(ctx, repo, &api, &verdict).await;
    }
    // #380: defensive re-validation of `spec.seed`, at the TOP so it also
    // covers the in-process bare-path filesystem arm below — which never
    // reaches the seed-arming pass and would otherwise create an EMPTY
    // repository while silently ignoring the seed, the exact failure #380
    // exists to prevent. (Admission refuses `spec.seed` on a bare path for
    // precisely that reason; this is the belt to that brace, for a CR that
    // reached etcd with the webhook disabled or bypassed.) Gated on
    // `spec.seed` being present, so it is a no-op for every repository that
    // predates #380. The ClusterRepository reconciler gets this for free — it
    // already runs the whole `validate_cluster_repository` aggregate.
    if repo.spec.seed.is_some() {
        let errs = validate::validate_repository_seed(
            repo.spec.seed.as_ref(),
            &repo.spec.backend,
            repo.spec.mode,
            repo.spec.create.as_ref(),
            RepositoryKind::Repository,
        );
        if let Some(first) = errs.into_iter().next() {
            return Err(Error::Validation(first.to_string()));
        }
    }

    let namespace = repo
        .namespace()
        .ok_or_else(|| Error::Invariant("Repository has no namespace".into()))?;
    let name = repo.name_any();
    // A uid is required to own anything (Jobs, discovered Snapshots).
    repo.uid()
        .ok_or_else(|| Error::Invariant("Repository has no uid".into()))?;
    let api: Api<Repository> = Api::namespaced(ctx.client.clone(), &namespace);

    // Version skew: a phase written by a NEWER kopiur. This reconciler DRIVES the
    // object — every path below re-derives the phase from the observed connect and
    // overwrites it — which is the right self-heal (a value we cannot read must not
    // park a repository forever), but it must be named before it happens. The
    // read-only classifications that consume this phase (`is_terminal_for_generation`,
    // `breaker_open_since`) all hold instead; see `io::warn_unreadable_phase`.
    if let Some(p @ RepositoryPhase::Unknown(_)) =
        repo.status.as_ref().and_then(|s| s.phase.as_ref())
    {
        io::warn_unreadable_phase("Repository", &namespace, &name, p.label());
    }

    // §14(e): a suspended Repository skips connect/bootstrap AND maintenance
    // projection entirely — a declarative pause. Surface it via a condition and back
    // off long; nothing else runs.
    if repo.spec.suspend {
        let conds = repo
            .status
            .as_ref()
            .map(|s| s.conditions.clone())
            .unwrap_or_default();
        let conditions = io::set_ready(
            &conds,
            repo.meta().generation,
            io::ReadyOutcome::Reconciling,
            "Suspended",
            "Repository is suspended (spec.suspend); skipping connect and maintenance",
        );
        let current = serde_json::to_value(&repo.status).ok();
        io::patch_status_if_changed(
            &api,
            &name,
            current.as_ref(),
            serde_json::json!({ "observedGeneration": repo.meta().generation, "conditions": conditions }),
        )
        .await?;
        return Ok(Action::requeue(Duration::from_secs(300)));
    }

    // #435: say something about an `allow-reinitialize` annotation that will NOT
    // lead to a re-initialize — a mismatched value (ignored, fail-safe) or a valid
    // one on a healthy repository (a deliberate no-op). One call, ahead of the
    // backend match, so the mover path and the in-process bare path share it.
    io::publish_reinitialize_ack_diagnostics(
        ctx,
        repo,
        "Repository",
        &name,
        Some(&namespace),
        repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&RepositoryPhase::Ready),
        repo.pinned_unique_id().as_deref(),
        repo.reinit_ack_raw(),
        &health::reinit_ack_arming(
            repo.status
                .as_ref()
                .map(|s| s.conditions.as_slice())
                .unwrap_or_default(),
        ),
    )
    .await;

    // The optional kopia web-UI server runs regardless of backend (the server pod
    // connects to the repository itself), so reconcile it before the backend match
    // below — whose object-store/volume branches return early — to ensure it is
    // applied/migrated/torn down on every (non-suspended) reconcile.
    reconcile_repository_server(ctx, repo, &namespace, &name).await?;

    // The controller may run kopia in-process for the FILESYSTEM backend only
    // (ADR §5.4 permits short idempotent ops; a *bare-path* filesystem repo is
    // reachable from the controller's own filesystem via a hostPath/shared mount,
    // or in the e2e harness). A filesystem repo backed by a PVC or an inline NFS
    // export is NOT reachable in-process, so — like object stores — it bootstraps
    // in a short mover Job that mounts the repo volume.
    // `Backend::in_process_filesystem` is the one exhaustive decision.
    match repo.spec.backend.in_process_filesystem() {
        Some(fs) => inprocess::reconcile_filesystem(ctx, repo, &name, &api, fs).await,
        // Volume-backed filesystem repos (PVC / inline NFS) and every object store
        // bootstrap via the mover Job. `filesystem_repo_volume` returns the
        // volume to mount (None for object stores → no extra volume).
        // Object-store backends run connect/create/status/catalog in a
        // short-lived mover Job (ADR §5.4): the controller cannot reach the
        // store in-process. The Job writes its result into the work-spec
        // ConfigMap; the controller (sole writer of the Repository status)
        // reads it back to set phase/uniqueId and materialize the catalog.
        None => bootstrap::bootstrap_via_mover(ctx, repo, &name, &api, &repo.spec.backend).await,
    }
}

/// Apply / migrate / tear down the optional kopia web-UI server for a `Repository`.
/// The server objects live in the Repository's own namespace and are owned by it
/// (owner-ref GC reaps them on deletion).
pub(crate) async fn reconcile_repository_server(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
) -> Result<()> {
    use crate::server::{ServerReconcileCtx, reconcile_server, settle_server};

    let route = repo.any().route()?;
    let storage = match &route {
        RepositoryRoute::Direct(storage) => storage,
        // `spec.server` is refused beside a kopia server, and the two cannot be swapped,
        // so there is nothing to host and nothing to tear down.
        RepositoryRoute::Server(_) => return Ok(()),
    };
    let desired_ns = repo.spec.server.as_ref().map(|_| namespace.to_string());
    let observed_ns = repo
        .status
        .as_ref()
        .and_then(|s| s.server.as_ref())
        .and_then(|sv| sv.namespace.clone());
    let owner = Some(io::owner_ref_for(repo, "Repository")?);

    let rc = ServerReconcileCtx {
        client: &ctx.client,
        instance: name,
        backend: &repo.spec.backend,
        encryption: storage.encryption(),
        server: repo.spec.server.as_ref(),
        read_only_mode: !repo.spec.mode.allows_writes(),
        target_namespace: desired_ns,
        observed_namespace: observed_ns,
        owner,
        extra_labels: Default::default(),
        repo_namespace: Some(namespace.to_string()),
        operator_namespace: ctx.operator_namespace.clone(),
        is_cluster: false,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        service_account: ctx.mover_service_account.as_deref(),
    };

    let reconciled = reconcile_server(&rc).await?;
    let api: Api<Repository> = Api::namespaced(ctx.client.clone(), namespace);
    settle_server(ctx, &api, repo, reconciled).await
}

/// The namespaced kind's scope: everything lives in the repository's own
/// namespace — the bootstrap Job, its credential Secrets, the managed
/// Maintenance, every discovered Snapshot.
impl RepoObject for Repository {
    const KIND: RepositoryKind = RepositoryKind::Repository;
    const KIND_STR: &'static str = "Repository";
    const OWNER_LABEL: &'static str = "kopiur.home-operations.com/repository";
    const CREDS_STEP: CredsStep = CredsStep::ResolveAndReapPrefix;

    fn any(&self) -> AnyRepository<'_> {
        AnyRepository::from(self)
    }
    fn status_json(&self) -> Option<serde_json::Value> {
        serde_json::to_value(&self.status).ok()
    }
    fn spec_create(&self) -> Option<&CreateBehavior> {
        self.spec.create.as_ref()
    }
    fn spec_catalog(&self) -> Option<&CatalogBounds> {
        self.spec.catalog.as_ref()
    }
    fn spec_health(&self) -> Option<&RepositoryHealthSpec> {
        self.spec.health.as_ref()
    }
    fn spec_bootstrap(&self) -> Option<&BootstrapSpec> {
        self.spec.bootstrap.as_ref()
    }
    fn spec_maintenance(&self) -> Option<&RepositoryMaintenanceSpec> {
        self.spec.maintenance.as_ref()
    }
    fn spec_mover_defaults(&self) -> Option<&MoverDefaults> {
        self.spec.mover_defaults.as_ref()
    }
    fn spec_parameters(&self) -> Option<&RepositoryParameters> {
        self.spec.parameters.as_ref()
    }
    fn spec_deletion_protection(&self) -> Option<&DeletionProtectionSpec> {
        self.spec.deletion_protection.as_ref()
    }
    fn spec_on_namespace_delete(&self) -> NamespaceDeletePolicy {
        self.spec.on_namespace_delete
    }
    fn status_last_reverify_at(&self) -> Option<&str> {
        self.status
            .as_ref()
            .and_then(|s| s.last_reverify_at.as_deref())
    }
    fn api(&self, client: &kube::Client) -> Api<Self> {
        Api::namespaced(
            client.clone(),
            self.metadata.namespace.as_deref().unwrap_or_default(),
        )
    }
    fn job_namespace(&self, _ctx: &Context) -> Result<String> {
        self.namespace()
            .ok_or_else(|| Error::Invariant("Repository has no namespace".into()))
    }
    fn seed_source_default_ns(&self, _ctx: &Context, job_ns: &str) -> String {
        // The repository's own namespace (== `job_ns`), the same rule its
        // credential `secretRef`s follow.
        job_ns.to_string()
    }
    fn maintenance_placement(&self, _ctx: &Context) -> Option<String> {
        // A namespaced Repository's Maintenance lives in the repo's namespace.
        self.namespace()
    }
    fn scan_owner<'a>(&'a self, name: &'a str) -> catalog::ScanOwner<'a> {
        catalog::ScanOwner::Repository {
            name,
            namespace: self.metadata.namespace.as_deref().unwrap_or_default(),
        }
    }
    fn placement(&self) -> catalog::Placement<'_> {
        catalog::Placement::Namespace(self.metadata.namespace.as_deref().unwrap_or_default())
    }
    fn extra_status(&self) -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::new()
    }
}

/// `error_policy` for the `Repository` controller.
pub fn error_policy(obj: Arc<Repository>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("Repository", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
pub(crate) mod tests;
