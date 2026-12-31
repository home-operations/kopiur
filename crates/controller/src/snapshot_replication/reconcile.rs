//! The `SnapshotReplication` reconcile entry point: resolve and hold on both
//! endpoints, gate on the identity-overlap verdict, then hand the CR to the
//! shared replication scheduling pass.

use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io::{self, ResolvedRepository};
use crate::replication_run::{
    Pass, REQUEUE_NOT_READY, ReplicationCr, drive_schedule, heal_resumed_phase,
    observe_and_count_runs, observe_held_manual_run, patch_ready_if_changed,
    replication_repository_hold, suspended,
};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::{SnapshotReplication, StorageOnlyConsumer, validate};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use super::{
    KIND, OverlapVerdict, REPLICATION_IDENTITY_OVERLAP_REASON, SrDriver,
    destination_identity_overlap, identity_sample, overlap_condition,
};

/// Reconcile a `SnapshotReplication`.
#[tracing::instrument(skip(repl, ctx), fields(kind = "SnapshotReplication", namespace = %repl.namespace().unwrap_or_default(), name = %repl.name_any()))]
pub async fn reconcile(
    repl: std::sync::Arc<SnapshotReplication>,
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
        .record_reconcile("SnapshotReplication", start.elapsed().as_secs_f64());
    result
}

async fn reconcile_inner(repl: &SnapshotReplication, ctx: &Context) -> Result<Action> {
    // Defensive re-validation (one validator, two callers).
    let errs = validate::validate_snapshot_replication(&repl.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let namespace = repl
        .namespace()
        .ok_or_else(|| Error::Invariant("SnapshotReplication has no namespace".into()))?;
    let name = repl.name_any();
    let api: Api<SnapshotReplication> = Api::namespaced(ctx.client.clone(), &namespace);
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
    //   `patch_ready_if_changed`, which short-circuits when nothing it writes
    //   changed); the waiting, healthy-idle and in-flight paths pass
    //   `phase: None` or do not patch, and the terminal `Succeeded`/`Failed` stamp comes from the mover
    //   at the END of a run. So the value PERSISTS — potentially a whole
    //   schedule interval, until the next run stamps over it.
    //
    // Which is exactly why the warn is unconditional and repeats on every pass
    // (every 30s while a Job is in flight, otherwise up to the requeue cap): the
    // log is the only place this skew surfaces, so it has to keep surfacing
    // until the operator upgrade finishes.
    if let Some(label) = repl.unreadable_phase() {
        io::warn_unreadable_phase("SnapshotReplication", &namespace, &name, label);
    }

    // Count any terminal run this reconciler has not counted yet, and learn the
    // single-flight answer from the same LIST. FIRST, before every gate: a run
    // that finished just before the CR was suspended (or before an endpoint
    // went un-Ready) must still be counted, and the early returns below would
    // otherwise skip it until its Job TTL-reaped uncounted.
    let observed = observe_and_count_runs(ctx, &job_api, KIND, &name).await?;

    // A suspended replication is skipped (surface phase + Ready=Reconciling).
    if repl.spec.suspend {
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return suspended(&api, repl, &namespace, &name).await;
    }
    heal_resumed_phase(&api, repl, &name, observed.has_active).await?;

    // Both endpoints are real repository CRs — resolve them (backend, encryption,
    // moverDefaults, CA bundles), source first for message determinism.
    // Launch-side (migrate Job inputs) — store-backed point reads (#382 M2).
    // Tenancy (#677) on BOTH ends, before any work: admission defers the
    // allowedNamespaces gate when a ClusterRepository did not exist yet. A
    // missing/refused end is reported on `Ready` before the error propagates.
    let resolved = resolve_endpoints(ctx, repl, &namespace).await;
    let (source, dest) = match resolved {
        Ok(pair) => pair,
        Err(e) => {
            report_unresolved_endpoint(&api, &name, repl, &e).await?;
            return Err(e);
        }
    };

    // Gate on BOTH repositories being Ready — an object-store repo must be
    // bootstrapped before `kopia snapshot migrate` can reach it. DISTINCT
    // reasons so `kubectl describe` names which end is holding the run.
    // #689: a SUSPENDED endpoint (either end) holds the run under
    // `RepositorySuspended`, naming which repository is suspended.
    if let Some((reason, message)) = endpoint_hold(ctx, repl, &namespace).await? {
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

    // A read-only destination can never take migrated snapshots: stalled until
    // the destination's `spec.mode` changes (spec-shaped, not transient).
    if !dest.mode.allows_writes() {
        patch_ready_if_changed(
            &api,
            &name,
            repl,
            io::ReadyOutcome::Stalled,
            "DestinationReadOnly",
            "destination repository is ReadOnly. Fix: set its spec.mode to ReadWrite, or \
             point destinationRef at another repository",
            None,
            None,
        )
        .await?;
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    // Runtime identity-overlap check (the webhook's admission-time sibling can
    // be raced by later policy edits — this is the standing backstop).
    let overlap = destination_identity_overlap(ctx, repl, &namespace).await?;
    if let OverlapVerdict::Stall { identities } = &overlap {
        patch_ready_if_changed(
            &api,
            &name,
            repl,
            io::ReadyOutcome::Stalled,
            REPLICATION_IDENTITY_OVERLAP_REASON,
            &format!(
                "pruning: mirrorSource would delete backups a destination SnapshotPolicy writes \
                 to the same identities ({}). Fix: exclude them in spec.selection, change the \
                 destination policy's identity, or turn off mirrorSource",
                identity_sample(identities)
            ),
            None,
            Some(&overlap_condition(&overlap)),
        )
        .await?;
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    let driver = SrDriver {
        source: &source,
        dest: &dest,
        overlap: &overlap,
    };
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

/// The first endpoint (source, then destination) whose repository holds the
/// run, as the `(reason, message)` to report — `None` when both are available.
/// DISTINCT not-Ready reasons per end so `kubectl describe` names which end is
/// holding the run; a suspended end reports `RepositorySuspended` (#689).
async fn endpoint_hold(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
) -> Result<Option<(&'static str, String)>> {
    let endpoints = [
        (
            &repl.spec.source_ref,
            (
                "WaitingForSourceRepository",
                "source repository is not Ready; deferring replication",
            ),
        ),
        (
            &repl.spec.destination_ref,
            (
                "WaitingForDestinationRepository",
                "destination repository is not Ready; deferring replication",
            ),
        ),
    ];
    for (rref, not_ready) in endpoints {
        let availability = io::repository_availability_cached(ctx, rref, namespace).await?;
        if let Some(hold) = replication_repository_hold(availability, not_ready, rref, namespace) {
            return Ok(Some(hold));
        }
    }
    Ok(None)
}

/// Resolve BOTH endpoint repositories for this run, source first for message
/// determinism: the controller-side tenancy gate ([`io::ensure_consumer_tenancy`],
/// #677 — admission defers it when a ClusterRepository did not exist yet) and the
/// store-backed point read (#382 M2) for each.
async fn resolve_endpoints(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
) -> Result<(ResolvedRepository, ResolvedRepository)> {
    let mut out = Vec::with_capacity(2);
    for (consumer, rref) in [
        (
            StorageOnlyConsumer::SnapshotReplicationSource,
            &repl.spec.source_ref,
        ),
        (
            StorageOnlyConsumer::SnapshotReplicationDestination,
            &repl.spec.destination_ref,
        ),
    ] {
        io::ensure_consumer_tenancy(ctx, rref, namespace).await?;
        out.push(io::resolve_storage_repository_cached(ctx, consumer, rref, namespace).await?);
    }
    let dest = out
        .pop()
        .ok_or_else(|| Error::Invariant("no destination resolved".into()))?;
    let source = out
        .pop()
        .ok_or_else(|| Error::Invariant("no source resolved".into()))?;
    Ok((source, dest))
}

/// Surface an endpoint that is missing or refused on `Ready` (issue #677), so the
/// hold is visible on the object rather than only in an Event. Other errors are
/// left to the error policy.
async fn report_unresolved_endpoint(
    api: &Api<SnapshotReplication>,
    name: &str,
    repl: &SnapshotReplication,
    err: &Error,
) -> Result<()> {
    let Some((reason, message)) = io::unresolved_repository_report(err, "endpoint repository")
    else {
        return Ok(());
    };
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
    .await
}

/// `error_policy` for the `SnapshotReplication` controller.
pub fn error_policy(
    obj: std::sync::Arc<SnapshotReplication>,
    err: &Error,
    ctx: std::sync::Arc<Context>,
) -> Action {
    error_policy_for("SnapshotReplication", obj.as_ref(), err, &ctx)
}
