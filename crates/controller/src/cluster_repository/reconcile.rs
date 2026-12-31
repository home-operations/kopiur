//! The `ClusterRepository` reconcile entry point: version-skew warning,
//! re-validation, the `spec.suspend` branch, then the shared storage lifecycle.

use crate::consts::SERVER_CLEANUP_FINALIZER;
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::health;
use crate::io;
use crate::repository::shared::RepoObject;
use crate::repository::{bootstrap, inprocess, park, status};
use kopiur_api::common::PhaseLabel;
use kopiur_api::{ClusterRepository, RepositoryPhase, validate};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};
use std::sync::Arc;
use std::time::Duration;

use super::{handle_cluster_deletion, reconcile_cluster_server};

/// Reconcile a `ClusterRepository`.
#[tracing::instrument(skip(repo, ctx), fields(kind = "ClusterRepository", name = %repo.name_any()))]
pub async fn reconcile(repo: Arc<ClusterRepository>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the ClusterRepository reflector completed
    // its initial LIST, so the `fetch_cluster_repository` point-read kernel may
    // serve from `ctx.crepo_store` from here on — see `Context::mark_crepo_synced`.
    ctx.mark_crepo_synced();
    let start = std::time::Instant::now();
    // #887: a child the apiserver rejected is surfaced as a non-terminal
    // `Stalled=True`, and cleared once a pass applies it.
    let result = io::surface_child_rejection(
        &Api::<ClusterRepository>::all(ctx.client.clone()),
        repo.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&repo, &ctx)),
    )
    .await;
    ctx.metrics
        .record_reconcile("ClusterRepository", start.elapsed().as_secs_f64());
    status::record_status_metrics(repo.as_ref(), &ctx, result.is_ok()).await;
    result
}

async fn reconcile_inner(repo: &ClusterRepository, ctx: &Context) -> Result<Action> {
    // Before anything that could create the repository, touch its Maintenance or
    // release its finalizer. A repository that is being deleted still cleans up
    // after itself, unless its spec no longer says where its Jobs ran.
    if let Some(verdict) = park::park_verdict(repo.any()) {
        let api = repo.api(&ctx.client);
        if repo.metadata.deletion_timestamp.is_some() && repo.any().route().is_ok() {
            return handle_cluster_deletion(ctx, repo, &repo.name_any(), &api).await;
        }
        return park::park(ctx, repo, &api, &verdict).await;
    }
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
    match repo.spec.backend.in_process_filesystem() {
        // A bare-path filesystem repo connects in-process — the same arm as a
        // namespaced Repository (maintenance-owner self-heal and index-blob
        // health included).
        Some(fs) => inprocess::reconcile_filesystem(ctx, repo, &name, &api, fs).await,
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
        // Object-store backends bootstrap via a short-lived mover Job (ADR
        // §5.4). The Job runs in the credentials Secret's namespace (so its
        // `envFrom` resolves) and is owned by this cluster-scoped CR (a
        // namespaced dependent may have a cluster-scoped owner; GC works).
        None => bootstrap::bootstrap_via_mover(ctx, repo, &name, &api, &repo.spec.backend).await,
    }
}

/// `error_policy` for the `ClusterRepository` controller.
pub fn error_policy(obj: Arc<ClusterRepository>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("ClusterRepository", obj.as_ref(), err, &ctx)
}
