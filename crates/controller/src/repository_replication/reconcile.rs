//! The `RepositoryReplication` reconcile entry point: re-validate, resolve and
//! hold on the source repository, then hand the CR to the shared replication
//! scheduling pass.

use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io::{self, ResolvedRepository};
use crate::replication_run::{
    Pass, REQUEUE_NOT_READY, ReplicationCr, drive_schedule, heal_resumed_phase,
    observe_and_count_runs, observe_held_manual_run, patch_ready_if_changed,
    replication_repository_hold, suspended,
};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::{RepositoryReplication, StorageOnlyConsumer, validate};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use super::{KIND, RrDriver};

/// Reconcile a `RepositoryReplication`.
#[tracing::instrument(skip(repl, ctx), fields(kind = "RepositoryReplication", namespace = %repl.namespace().unwrap_or_default(), name = %repl.name_any()))]
pub async fn reconcile(
    repl: std::sync::Arc<RepositoryReplication>,
    ctx: std::sync::Arc<Context>,
) -> Result<Action> {
    let start = std::time::Instant::now();
    // #887: a child the apiserver rejected is surfaced as a non-terminal
    // `Stalled=True`, and cleared once a pass applies it.
    let result = crate::io::surface_child_rejection_in_namespace(
        &ctx.client,
        repl.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&repl, &ctx)),
    )
    .await;
    ctx.metrics
        .record_reconcile("RepositoryReplication", start.elapsed().as_secs_f64());
    result
}

async fn reconcile_inner(repl: &RepositoryReplication, ctx: &Context) -> Result<Action> {
    // Defensive re-validation (one validator, two callers).
    let errs = validate::validate_repository_replication(&repl.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let namespace = repl
        .namespace()
        .ok_or_else(|| Error::Invariant("RepositoryReplication has no namespace".into()))?;
    let name = repl.name_any();
    let api: Api<RepositoryReplication> = Api::namespaced(ctx.client.clone(), &namespace);
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), &namespace);

    // Version skew: a phase written by a NEWER kopiur. Two facts shape what this
    // warning is for, and neither is the prompt-overwrite story the other
    // drivers have (see `io::warn_unreadable_phase`):
    //
    // - Nothing below READS `status.phase` — no branch, no gate, no dedupe — so
    //   an unreadable value changes no behavior: the replication keeps running
    //   its schedule normally.
    // - Nothing below promptly rewrites it either. Only the suspended path and
    //   the failure paths (a failed Job, or an idle pass carrying a stall from
    //   a requested run) pass a phase at all (and both go through
    //   `patch_ready_if_changed`, which short-circuits when the `Ready`
    //   condition is unchanged); the waiting, healthy-idle and in-flight paths
    //   pass `phase: None` or do not patch, and the terminal `Succeeded`/`Failed`
    //   stamp comes from the mover at the END of a run. So the value PERSISTS —
    //   potentially a whole schedule interval, until the next run stamps over it.
    //
    // Which is exactly why the warn is unconditional and repeats on every pass
    // (every 30s while a Job is in flight, otherwise up to the requeue cap): the
    // log is the only place this skew surfaces, so it has to keep surfacing
    // until the operator upgrade finishes.
    if let Some(label) = repl.unreadable_phase() {
        io::warn_unreadable_phase("RepositoryReplication", &namespace, &name, label);
    }

    // Count any terminal run this reconciler has not counted yet, and learn the
    // single-flight answer from the same LIST. FIRST, before every gate: a run
    // that finished just before the CR was suspended (or before its repository
    // went un-Ready) must still be counted, and the early returns below would
    // otherwise skip it until its Job TTL-reaped uncounted.
    let observed = observe_and_count_runs(ctx, &job_api, KIND, &name).await?;

    // §14(e): a suspended replication is skipped (surface phase + Ready=Reconciling).
    if repl.spec.suspend {
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return suspended(&api, repl, &namespace, &name).await;
    }
    heal_resumed_phase(&api, repl, &name, observed.has_active).await?;

    let source_ref = &repl.spec.source_ref;
    // Tenancy (#677) first: admission defers the allowedNamespaces gate when the
    // ClusterRepository did not exist yet. Then the launch-side (mirror Job
    // inputs) store-backed point read (#382 M2). A source that is missing or
    // refused is reported on `Ready` (reason `MissingDependency`/`BlockedOnGrant`)
    // before the error propagates to the error policy's Event + requeue; the
    // ClusterRepository/Repository watch re-enqueues this CR the moment the
    // source appears, so recovery is automatic.
    let repo = resolve_source(ctx, repl, &api, &name, &namespace).await?;

    // Gate on the source repository being strictly Ready. This DELIBERATELY
    // diverges from maintenance's G7 since #413: the #345 circuit breaker
    // pauses replication (fanning `sync-to` Jobs at a degraded backend is
    // doomed work), whereas maintenance is exempt because it is the cure for
    // a Degraded-because-slow repository.
    // #689: a SUSPENDED source repository holds the run under its own
    // `RepositorySuspended` reason.
    let availability = io::repository_availability_cached(ctx, source_ref, &namespace).await?;
    if let Some((reason, message)) = replication_repository_hold(
        availability,
        (
            crate::consts::WAITING_FOR_REPOSITORY_REASON,
            "source repository is not Ready; deferring replication",
        ),
        source_ref,
        &namespace,
    ) {
        patch_ready_if_changed(
            &api,
            &name,
            repl,
            io::ReadyOutcome::Reconciling,
            reason,
            &message,
            None,
            None,
        )
        .await?;
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    let driver = RrDriver { repo: &repo };
    let (api, job_api, namespace, name) = (&api, &job_api, namespace.as_str(), name.as_str());
    let pass = Pass {
        ctx,
        repl,
        api,
        job_api,
        namespace,
        name,
        driver: &driver,
        observed,
    };
    drive_schedule(&pass).await
}

/// Resolve the replication's source repository for this run: the controller-side
/// tenancy gate ([`io::ensure_consumer_tenancy`], #677) and then the store-backed
/// point read. On a missing or refused source, surface it on `Ready` before
/// returning the error (see the call site).
async fn resolve_source(
    ctx: &Context,
    repl: &RepositoryReplication,
    api: &Api<RepositoryReplication>,
    name: &str,
    namespace: &str,
) -> Result<ResolvedRepository> {
    let source_ref = &repl.spec.source_ref;
    let resolved = match io::ensure_consumer_tenancy(ctx, source_ref, namespace).await {
        Ok(()) => {
            let consumer = StorageOnlyConsumer::RepositoryReplicationSource;
            io::resolve_storage_repository_cached(ctx, consumer, source_ref, namespace).await
        }
        Err(e) => Err(e),
    };
    let err = match resolved {
        Ok(repo) => return Ok(repo),
        Err(e) => e,
    };
    if let Some((reason, message)) = io::unresolved_repository_report(&err, "source repository") {
        patch_ready_if_changed(
            api,
            name,
            repl,
            io::ReadyOutcome::Reconciling,
            reason,
            &message,
            None,
            None,
        )
        .await?;
    }
    Err(err)
}

/// `error_policy` for the `RepositoryReplication` controller.
pub fn error_policy(
    obj: std::sync::Arc<RepositoryReplication>,
    err: &Error,
    ctx: std::sync::Arc<Context>,
) -> Action {
    error_policy_for("RepositoryReplication", obj.as_ref(), err, &ctx)
}
