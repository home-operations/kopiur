//! The `ClusterRepository` reconciler (ADR §3.2, §2.3).
//!
//! Same storage lifecycle as [`crate::repository`] (connect/create, status,
//! catalog scan), plus the cluster-scoped placement rule for discovered
//! `Snapshot` CRs (ADR §2.3): a discovered snapshot is materialized in the
//! namespace named by its identity hostname **if** that namespace exists and is
//! in `allowedNamespaces`; otherwise it falls back to `catalog.fallbackNamespace`
//! — extended (M4, multi-cluster shared repo) to classify each hostname
//! `Bare`/`OwnCluster`/`ForeignCluster` first (`identityDefaults.cluster`) and
//! drop/collect another cluster's snapshots per `catalog.foreignSnapshots`.
//!
//! [`crate::catalog::decide_cluster_placement`] encodes that rule purely and is
//! unit-tested; the existence check and `Snapshot` creation are the thin IO parts
//! ([`crate::catalog::scan`]).
//!
//! The storage lifecycle is shared with the namespaced reconciler through
//! `crate::repository::shared::RepoObject` — implemented for
//! `ClusterRepository` below, where every cluster-scope fact lives: the Job
//! namespace defaults to the operator's, metrics carry an empty namespace label,
//! the Maintenance lands in `spec.maintenance.namespace` (else the operator's).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::backend::Backend;
use kopiur_api::common::{
    CatalogBounds, CreateBehavior, DeletionProtectionSpec, MoverDefaults, NamespaceDeletePolicy,
    PhaseLabel, RepositoryKind,
};
use kopiur_api::maintenance::RepositoryMaintenanceSpec;
use kopiur_api::repository::{
    AnyRepository, BootstrapSpec, RepositoryHealthSpec, RepositoryParameters,
};
use kopiur_api::{ClusterRepository, RepositoryPhase, validate};

use crate::catalog;
use crate::consts::{
    CLUSTER_REPOSITORY_LABEL, CLUSTER_REPOSITORY_UID_LABEL, SERVER_CLEANUP_FINALIZER,
};
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::health;
use crate::io;
use crate::repository::shared::{CredsStep, RepoObject};
use crate::repository::{bootstrap, inprocess, status};
use crate::server::{
    ServerReconcileCtx, delete_mirrored_creds, generated_secret_name, reconcile_server,
    server_object_name, server_status_json,
};

/// Resolve where a `ClusterRepository`'s managed (namespaced) `Maintenance` CR
/// should live (ADR §3.7): `spec.maintenance.namespace` if set, else the
/// operator's own namespace (`KOPIUR_NAMESPACE`). `None` when neither is available —
/// `ensure_maintenance` then surfaces an actionable `MaintenanceNamespaceUnresolved`
/// condition rather than guessing.
fn cluster_maintenance_placement(ctx: &Context, repo: &ClusterRepository) -> Option<String> {
    cluster_maintenance_placement_in(repo, ctx.operator_namespace.as_deref())
}

/// **Pure** core of [`cluster_maintenance_placement`], so the Maintenance
/// reconciler's tenancy exemption can recognise the managed object by the SAME
/// placement rule that created it.
pub(crate) fn cluster_maintenance_placement_in(
    repo: &ClusterRepository,
    operator_namespace: Option<&str>,
) -> Option<String> {
    repo.spec
        .maintenance
        .as_ref()
        .and_then(|m| m.namespace.clone())
        .or_else(|| operator_namespace.map(str::to_string))
}

/// Which namespace a cluster-scoped repository reads its credential `Secret` from (and
/// therefore runs its bootstrap `Job` in): the reference's explicit `namespace` if set,
/// else the operator's own namespace (`KOPIUR_NAMESPACE`).
///
/// A `ClusterRepository` has no namespace of its own, so "absent = the referrer's
/// namespace" cannot mean anything for it. Rather than refuse the object (#232: the
/// reconcile hard-errored `passwordSecretRef.namespace is required`, contradicting the
/// field's own documentation), default to the operator namespace — the same rule
/// [`cluster_maintenance_placement`] already applies to `spec.maintenance.namespace`, and
/// the namespace where a chart install's repository Secret conventionally lives.
///
/// Only an off-chart install with no `KOPIUR_NAMESPACE` has neither, and that is a real
/// misconfiguration: refuse it with both fixes rather than guess a namespace. Pure.
pub(crate) fn cluster_secret_namespace(
    explicit: Option<&str>,
    operator_namespace: Option<&str>,
) -> Result<String> {
    explicit
        .or(operator_namespace)
        .map(str::to_string)
        .ok_or_else(|| {
            Error::Validation(
                "cannot find the ClusterRepository's credential Secret: both \
                 encryption.passwordSecretRef.namespace and KOPIUR_NAMESPACE are unset. Fix: set \
                 encryption.passwordSecretRef.namespace, or set KOPIUR_NAMESPACE on the \
                 controller (the Helm chart does this)."
                    .into(),
            )
        })
}

/// Reconcile a `ClusterRepository`.
#[tracing::instrument(skip(repo, ctx), fields(kind = "ClusterRepository", name = %repo.name_any()))]
pub async fn reconcile(repo: Arc<ClusterRepository>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the ClusterRepository reflector completed
    // its initial LIST, so the `fetch_cluster_repository` point-read kernel may
    // serve from `ctx.crepo_store` from here on — see `Context::mark_crepo_synced`.
    ctx.mark_crepo_synced();
    let start = std::time::Instant::now();
    let result = reconcile_inner(&repo, &ctx).await;
    ctx.metrics
        .record_reconcile("ClusterRepository", start.elapsed().as_secs_f64());
    status::record_status_metrics(repo.as_ref(), &ctx, result.is_ok()).await;
    result
}

async fn reconcile_inner(repo: &ClusterRepository, ctx: &Context) -> Result<Action> {
    let errs = validate::validate_cluster_repository(&repo.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let name = repo.name_any();
    let api: Api<ClusterRepository> = Api::all(ctx.client.clone());

    // Version skew — see the `Repository` mirror of this block: the reconciler
    // drives the object and will overwrite a phase it cannot read, so name it first.
    if let Some(p @ RepositoryPhase::Unknown(_)) =
        repo.status.as_ref().and_then(|s| s.phase.as_ref())
    {
        io::warn_unreadable_phase("ClusterRepository", "", &name, p.label());
    }

    // Deletion: a cluster-scoped owner cannot own its namespaced server children,
    // so owner-ref GC can't reap them — clean up explicitly via the finalizer.
    if repo.metadata.deletion_timestamp.is_some() {
        return handle_cluster_deletion(ctx, repo, &name, &api).await;
    }

    // Ensure the cleanup finalizer while a server is configured, so the deletion
    // path above can run before the CR is removed.
    //
    // #380 widened it to also hold while a `spec.seed` is ARMED — i.e. while a
    // bootstrap Job that can legitimately run for 24h may be in flight. That
    // Job is namespaced and its owner is cluster-scoped, so Kubernetes forbids
    // the ownerReference and nothing GCs it; without the finalizer the CR
    // vanishes instantly and the seeding pod keeps copying a whole repository
    // into a backend nobody manages any more. Released the moment the seed is
    // no longer armed (`status.uniqueId` pinned), by the symmetric removal
    // below. The CONSTANT keeps its `server-cleanup` name deliberately:
    // renaming a finalizer strands the old string on every existing object,
    // where nothing would ever remove it.
    let server_enabled = repo.spec.server.is_some();
    let seed_job_may_be_in_flight = kopiur_api::seed::seed_armed(
        repo.spec.seed.as_ref(),
        repo.status.as_ref().and_then(|s| s.unique_id.as_deref()),
    );
    let hold_cleanup_finalizer = server_enabled || seed_job_may_be_in_flight;
    if hold_cleanup_finalizer && io::ensure_finalizer(&api, repo, SERVER_CLEANUP_FINALIZER).await? {
        return Ok(Action::requeue(Duration::from_secs(2)));
    }

    // §14(e): a suspended ClusterRepository skips connect/bootstrap and maintenance
    // projection — a declarative pause surfaced via a condition.
    if repo.spec.suspend {
        let conds = repo
            .status
            .as_ref()
            .map(|s| s.conditions.clone())
            .unwrap_or_default();
        let conditions = io::set_ready(
            &conds,
            repo.metadata.generation,
            io::ReadyOutcome::Reconciling,
            "Suspended",
            "ClusterRepository is suspended (spec.suspend); skipping connect and maintenance",
        );
        let current = serde_json::to_value(&repo.status).ok();
        io::patch_status_if_changed(
            &api,
            &name,
            current.as_ref(),
            serde_json::json!({ "observedGeneration": repo.metadata.generation, "conditions": conditions }),
        )
        .await?;
        return Ok(Action::requeue(Duration::from_secs(300)));
    }

    // The optional kopia web-UI server runs regardless of backend (the server pod
    // connects to the repository itself). Reconcile it before the backend match
    // below — whose branches return early — so it is applied/migrated/torn down on
    // every reconcile. Children live in `spec.server.namespace` (cluster-scoped
    // owners can't own them); cleanup is via the finalizer + back-reference labels.
    //
    // Degrade, don't crash: the web UI is auxiliary — backups and restores do not depend on
    // it — so a problem here must NOT abort the reconcile before the backend match below,
    // which is what actually bootstraps the repository. It used to `?`, so a server whose
    // credentials Secret is not where we expect (e.g. an absent `passwordSecretRef.namespace`
    // now resolving to the operator namespace rather than the server's) would take the whole
    // repository down with it. Surface it as a Warning and carry on.
    if let Err(e) = reconcile_cluster_server(ctx, repo, &name, &api).await {
        tracing::warn!(error = %e, repo = %name, "could not reconcile the kopia repository server; the repository is unaffected");
        io::publish_warning_event(
            ctx,
            repo,
            "RepositoryServerDegraded",
            "CheckRepositoryServer",
            &kopiur_api::Diagnostic::new(
                "could not reconcile the kopia repository server (spec.server)",
            )
            .because("backups and restores are unaffected")
            .fix(
                "if the server's credentials Secret is in the server's namespace, set \
                 encryption.passwordSecretRef.namespace; see the operator log for the error",
            )
            .to_string(),
        )
        .await;
    }
    // Once neither a server nor an armed seed needs it (and any teardown above
    // has run), the cleanup finalizer is no longer needed. Symmetric with the
    // ensure above — an asymmetry here would either wedge deletion forever or
    // drop the hold mid-seed.
    if !hold_cleanup_finalizer {
        io::remove_finalizer(&api, repo, SERVER_CLEANUP_FINALIZER).await?;
    }

    // #435: report an `allow-reinitialize` annotation that will NOT lead to a
    // re-initialize — see the namespaced twin. `namespace: None`: a
    // `ClusterRepository` is cluster-scoped, so the command carries no `-n`.
    io::publish_reinitialize_ack_diagnostics(
        ctx,
        repo,
        "ClusterRepository",
        &name,
        None,
        repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&RepositoryPhase::Ready),
        repo.status.as_ref().and_then(|s| s.unique_id.as_deref()),
        repo.reinit_ack_raw(),
        &health::reinit_ack_arming(
            repo.status
                .as_ref()
                .map(|s| s.conditions.as_slice())
                .unwrap_or_default(),
        ),
    )
    .await;

    // Same connect/create/status lifecycle as Repository (`crate::repository`'s
    // shared modules). A cluster-scoped secret ref has no referrer namespace to
    // inherit, so an absent one resolves to the operator's namespace
    // (`cluster_secret_namespace`).
    match &repo.spec.backend {
        // A PVC/NFS-backed filesystem repo is NOT reachable from the controller
        // in-process (the controller pod can't mount the repo volume), so — exactly
        // like a namespaced Repository and like object stores — it bootstraps in a
        // short mover Job that mounts the volume. WITHOUT this guard the in-process
        // connect/create runs in the CONTROLLER pod where the volume isn't
        // mounted, "creates" the repo in the wrong place, and FALSELY reports `Ready`
        // while the real PVC stays empty — so every consumer then fails far away with
        // a cryptic `repository not initialized in the provided storage`. Routing
        // through the mover Job also makes the status honest: a failed bootstrap Job
        // surfaces `Failed`/`Degraded` + an actionable Event, never a misleading
        // `Ready`.
        Backend::Filesystem(fs) if fs.volume.is_some() => {
            bootstrap::bootstrap_via_mover(ctx, repo, &name, &api, &repo.spec.backend).await
        }
        // A bare-path filesystem repo connects in-process — the same arm as a
        // namespaced Repository (maintenance-owner self-heal and index-blob
        // health included).
        Backend::Filesystem(fs) => {
            inprocess::reconcile_filesystem(ctx, repo, &name, &api, fs).await
        }
        // Object-store backends bootstrap via a short-lived mover Job (ADR
        // §5.4). The Job runs in the credentials Secret's namespace (so its
        // `envFrom` resolves) and is owned by this cluster-scoped CR (a
        // namespaced dependent may have a cluster-scoped owner; GC works).
        other => bootstrap::bootstrap_via_mover(ctx, repo, &name, &api, other).await,
    }
}

/// Apply / migrate / tear down the optional kopia web-UI server for a
/// `ClusterRepository`. Children live in `spec.server.namespace` (cluster-scoped
/// owners can't own them), tracked by back-reference labels for `.watches()` and
/// finalizer cleanup.
async fn reconcile_cluster_server(
    ctx: &Context,
    repo: &ClusterRepository,
    name: &str,
    api: &Api<ClusterRepository>,
) -> Result<()> {
    let cluster_server = repo.spec.server.as_ref();
    let desired_ns = cluster_server.map(|s| s.namespace.clone());
    let observed_ns = repo
        .status
        .as_ref()
        .and_then(|s| s.server.as_ref())
        .and_then(|sv| sv.namespace.clone());

    let uid = repo.uid().unwrap_or_default();
    let extra_labels = BTreeMap::from([
        (CLUSTER_REPOSITORY_LABEL.to_string(), name.to_string()),
        (CLUSTER_REPOSITORY_UID_LABEL.to_string(), uid),
    ]);

    // Which namespace each credential Secret is mirrored from is decided per-ref
    // by `server::plan_server_creds` (explicit ref namespace → operator namespace
    // → server namespace as last resort — the same rule the repository itself
    // uses via `cluster_secret_namespace`, so "absent" means ONE thing on a
    // ClusterRepository).
    let rc = ServerReconcileCtx {
        client: &ctx.client,
        instance: name,
        backend: &repo.spec.backend,
        encryption: &repo.spec.encryption,
        server: cluster_server.map(|s| &s.server),
        read_only_mode: !repo.spec.mode.allows_writes(),
        target_namespace: desired_ns,
        observed_namespace: observed_ns,
        owner: None,
        extra_labels,
        repo_namespace: None,
        operator_namespace: ctx.operator_namespace.clone(),
        is_cluster: true,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        service_account: ctx.mover_service_account.as_deref(),
    };

    let outcome = reconcile_server(&rc).await?;
    if let Some(status) = server_status_json(&outcome) {
        io::patch_status(api, name, status).await?;
    }
    Ok(())
}

/// On `ClusterRepository` deletion, tear down the server children in their
/// namespace (owner-ref GC can't, being cross-scope), then drop the finalizer.
async fn handle_cluster_deletion(
    ctx: &Context,
    repo: &ClusterRepository,
    name: &str,
    api: &Api<ClusterRepository>,
) -> Result<Action> {
    if !repo
        .finalizers()
        .iter()
        .any(|f| f == SERVER_CLEANUP_FINALIZER)
    {
        return Ok(Action::await_change());
    }

    // The namespace to clean is the last-applied one (pinned to status), falling
    // back to the spec's target.
    let ns = repo
        .status
        .as_ref()
        .and_then(|s| s.server.as_ref())
        .and_then(|sv| sv.namespace.clone())
        .or_else(|| repo.spec.server.as_ref().map(|s| s.namespace.clone()));

    if let Some(ns) = ns {
        io::delete_server_objects(
            &ctx.client,
            &ns,
            &server_object_name(name),
            Some(&generated_secret_name(name)),
        )
        .await?;
        delete_mirrored_creds(&ctx.client, &ns, name).await?;
    }

    // An in-flight bootstrap Job outlives its `ClusterRepository` (#380). A
    // cluster-scoped owner cannot own a namespaced Job — Kubernetes forbids the
    // cross-scope ownerReference — so nothing GCs it, and a SEEDING bootstrap is
    // the case where that stops being cosmetic: it can run for 24h, holding a
    // pod and copying a whole repository into a backend nobody is managing any
    // more, long after the CR that asked for it is gone. Delete it here.
    //
    // Best-effort and separate from the Secret cleanup above: a Job that has
    // already finished (or was never created) is an ordinary miss, and cleanup
    // must not wedge a deletion.
    match cluster_secret_namespace(
        io::repo_credentials(&repo.spec.encryption)
            .namespace
            .as_deref(),
        ctx.operator_namespace.as_deref(),
    ) {
        Ok(job_ns) => {
            // Both the current name and a pre-#547 uncapped one still in flight.
            let names = std::iter::once(crate::naming::discovery_job_name(name))
                .chain(crate::naming::legacy_discovery_job_name(name));
            for job_name in names {
                if let Err(e) = io::delete_mover_run(&ctx.client, &job_ns, &job_name).await {
                    tracing::warn!(
                        repo = %name, namespace = %job_ns, job = %job_name, error = %e,
                        "could not delete the bootstrap Job while finalizing the \
                         ClusterRepository; it may keep running until its own deadline"
                    );
                }
            }
        }
        // Not silently swallowed: if we cannot work out which namespace the Job
        // runs in, we cannot reap it, and a seeding Job can legitimately keep
        // running for 24h after its CR is gone. Never fatal — a deletion must
        // not wedge on cleanup — but it must be visible, because the leftover
        // pod is otherwise invisible from the (now-deleted) CR.
        Err(e) => tracing::warn!(
            repo = %name, error = %e,
            "cannot find the bootstrap Job's namespace while deleting the ClusterRepository; \
             a running bootstrap or seeding Job may continue until its deadline. Fix: set \
             encryption.passwordSecretRef.namespace or KOPIUR_NAMESPACE, then delete the \
             `<name>-discovery` Job by hand."
        ),
    }

    io::remove_finalizer(api, repo, SERVER_CLEANUP_FINALIZER).await?;
    Ok(Action::await_change())
}

/// Count of namespaces a `List`/`All` gate resolves to (selector requires a live
/// namespace list and is reported as 0 here without that lookup).
fn allowed_namespace_count(allowed: &kopiur_api::AllowedNamespaces) -> i64 {
    use kopiur_api::AllowedNamespaces;
    match allowed {
        AllowedNamespaces::List(ns) => ns.len() as i64,
        AllowedNamespaces::All(true) => -1, // sentinel: all
        AllowedNamespaces::All(false) => 0,
        AllowedNamespaces::Selector(_) => 0,
    }
}

/// The cluster-scoped kind's scope: no namespace of its own, so the bootstrap
/// Job runs in the credential Secret's namespace (explicit, else the
/// operator's), metric labels carry an empty namespace, the managed Maintenance
/// lands in `spec.maintenance.namespace` (else the operator's), and discovered
/// Snapshots are placed per `allowedNamespaces` / `catalog.fallbackNamespace`.
impl RepoObject for ClusterRepository {
    const KIND: RepositoryKind = RepositoryKind::ClusterRepository;
    const KIND_STR: &'static str = "ClusterRepository";
    const OWNER_LABEL: &'static str = "kopiur.home-operations.com/cluster-repository";
    const CREDS_STEP: CredsStep = CredsStep::PresenceOnly;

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
    fn status_unique_id(&self) -> Option<&str> {
        self.status.as_ref().and_then(|s| s.unique_id.as_deref())
    }
    fn status_last_reverify_at(&self) -> Option<&str> {
        self.status
            .as_ref()
            .and_then(|s| s.last_reverify_at.as_deref())
    }
    fn api(&self, client: &kube::Client) -> Api<Self> {
        Api::all(client.clone())
    }
    fn job_namespace(&self, ctx: &Context) -> Result<String> {
        cluster_secret_namespace(
            self.spec
                .encryption
                .password_secret_ref
                .namespace
                .as_deref(),
            ctx.operator_namespace.as_deref(),
        )
    }
    fn seed_source_default_ns(&self, ctx: &Context, job_ns: &str) -> String {
        // No namespace of its own: the operator's, else the Job's.
        ctx.operator_namespace
            .clone()
            .unwrap_or_else(|| job_ns.to_string())
    }
    fn maintenance_placement(&self, ctx: &Context) -> Option<String> {
        cluster_maintenance_placement(ctx, self)
    }
    fn scan_owner<'a>(&'a self, name: &'a str) -> catalog::ScanOwner<'a> {
        catalog::ScanOwner::ClusterRepository { name }
    }
    fn placement(&self) -> catalog::Placement<'_> {
        catalog::Placement::Cluster {
            allowed: &self.spec.allowed_namespaces,
            fallback: self
                .spec
                .catalog
                .as_ref()
                .and_then(|c| c.fallback_namespace.as_deref()),
        }
    }
    fn extra_status(&self) -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::from_iter([(
            "allowedNamespaceCount".to_string(),
            serde_json::json!(allowed_namespace_count(&self.spec.allowed_namespaces)),
        )])
    }
}

/// `error_policy` for the `ClusterRepository` controller.
pub fn error_policy(obj: Arc<ClusterRepository>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("ClusterRepository", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
