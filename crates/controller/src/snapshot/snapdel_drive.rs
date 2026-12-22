//! Driving one Snapshot through the batched per-repository deletion (ADR-0006):
//! join or wait on a `snapdel-*` batch Job, and adopt a legacy per-Snapshot
//! delete Job left by an older operator.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::DeleteParams;
use kube::runtime::controller::Action;
use kube::runtime::reflector::Store;
use kube::{Api, ResourceExt};

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryRef;

use crate::metrics::{BatchMemberOutcome, SnapshotDeletionOutcome};

use crate::consts::SNAPSHOT_CLEANUP_FINALIZER;
use crate::context::Context;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};

use super::{
    DeleteJobPlacement, DeletionRequeue, MemberDisposition, batch_job_placement, capped_name,
    deletion_requeue, finalizer_holding_snapshot_uids, fire_batch, job_terminal_state,
    list_repo_batch_jobs, member_disposition, orphan_snapshot, reap_batch_jobs,
};

/// The per-repository BATCH delete dispatcher (mass-deletion protection), run by
/// [`execute_delete_snapshot`] where the retired per-CR `{name}-delete` Job used
/// to be created. One mover Job (`SnapshotDeleteBatch`, M1) deletes MANY members'
/// kopia manifests over a single connect, gated by the pure decision layer
/// ([`super::batch`]), CREATEd (never SSA-applied), and reaped explicitly.
///
/// Order (brief §1): honor any LEGACY per-CR delete Job (upgrade shim, §0);
/// resolve placement (§1, orphan when nothing survivable can host the Job); gate
/// on the snapshot store being synced (operator PRUNES flow here withOUT the
/// breaker's own store gate, so the dispatcher needs its own fail-safe); LIST
/// this repository's batch Jobs ONCE (§2), reap the drained/aged terminal ones,
/// and classify THIS CR against that same list; if it is not yet a member, decide
/// whether to fire a fresh wave (§3).
#[allow(clippy::too_many_arguments)]
pub(super) async fn drive_batch_deletion(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    snapshot_id: &str,
    ns_terminating: bool,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
) -> Result<Action> {
    // §0 upgrade shim (runs BEFORE placement so a legacy Job is honored even when
    // the batch placement would orphan): a pre-batch `{name}-delete` Job still
    // owns this deletion.
    if let Some(action) =
        adopt_legacy_delete_job(backup, ctx, api, namespace, name, snapshot_id, repo).await?
    {
        return Ok(action);
    }

    // §1 placement: the repository's home namespace (or the operator namespace for
    // a ClusterRepository); orphan when nothing survivable can host the Job.
    let job_ns = match batch_job_placement(
        repo.repo_namespace.as_deref(),
        ctx.operator_namespace.as_deref(),
        ns_terminating.then_some(namespace),
    ) {
        DeleteJobPlacement::RunIn(ns) => ns,
        DeleteJobPlacement::OrphanFallback { reason } => {
            return orphan_snapshot(backup, ctx, api, namespace, name, &reason).await;
        }
    };

    // Fail-safe store gate: never fire (or reap against) an unsynced SNAPSHOT
    // store — a cold cache must never read as "nothing pending". The breaker
    // already defers external-destructive CRs, but PRUNES reach here un-gated, so
    // the dispatcher repeats the check (same requeue as `StoresNotSynced`).
    //
    // NOTE (IMPORTANT-3): this gate INTENTIONALLY covers only the snapshot store,
    // not the SCHEDULE store. The plan originally gated both, but a hard
    // schedule-store gate here would defer EVERY deletion (prunes included) on a
    // cluster that legitimately has zero SnapshotSchedules until the empty-cluster
    // startup sync flips the flag. The refined design instead lets the FIRE set's
    // `fire_eligible` narrow just the schedule-OWNED members while the schedule
    // store is unsynced (`schedule_synced` → IMPORTANT-3a), so an unowned
    // deletion is never blocked on the schedule store's readiness.
    let Some(store) = ctx.synced_snapshot_store() else {
        tracing::info!(backup = %name, "snapshot store not synced yet; deferring batch deletion (no destructive work)");
        return Ok(Action::requeue(Duration::from_secs(15)));
    };

    dispatch_batch_for_member(
        backup,
        ctx,
        api,
        namespace,
        name,
        snapshot_id,
        &job_ns,
        repo_ref,
        repo,
        store,
    )
    .await
}

/// §2/§3 of [`drive_batch_deletion`], split out to keep that entry point under the
/// complexity ratchet: LIST this repository's batch Jobs ONCE, reap the drained/
/// aged terminal ones, classify THIS CR against that SAME list, and act — release
/// on a covered SUCCEEDED Job, back off on a FAILED one, poll a LIVE one, else
/// decide whether to fire a fresh wave ([`fire_batch`]).
#[allow(clippy::too_many_arguments)]
pub(super) async fn dispatch_batch_for_member(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    snapshot_id: &str,
    job_ns: &str,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
    store: &Store<Snapshot>,
) -> Result<Action> {
    let state = store.state();
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), job_ns);
    let views = list_repo_batch_jobs(&job_api, repo_ref).await?;
    // This LIST shows every batch Job it returned to the delete ledger, so a
    // created wave's reservation is retired before the reap below can delete
    // its Job unseen (see `DeleteAdmissionLedger::observed`).
    ctx.delete_admissions.observed(
        &views
            .iter()
            .map(|v| crate::pool::job_key(job_ns, &v.name))
            .collect(),
    );
    // Reap the drained/aged terminal Jobs (the SINGLE whole-Job metric point),
    // then classify THIS CR against the SAME list.
    reap_batch_jobs(
        &job_api,
        ctx,
        &views,
        &finalizer_holding_snapshot_uids(&state),
    )
    .await;
    let uid = backup.uid().unwrap_or_default();
    match member_disposition(&uid, &views) {
        MemberDisposition::LiveMember => {
            Ok(Action::requeue(deletion_requeue(DeletionRequeue::LiveJob)))
        }
        MemberDisposition::SucceededMember => {
            io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
            ctx.metrics
                .inc_snapshot_deletion(namespace, SnapshotDeletionOutcome::Deleted);
            ctx.metrics
                .inc_snapshot_delete_batch_members(BatchMemberOutcome::Deleted, 1);
            tracing::info!(backup = %name, %snapshot_id, "snapshot deleted by batch Job; finalizer removed");
            Ok(Action::await_change())
        }
        MemberDisposition::FailedMember => {
            ctx.metrics.inc_snapshot_deletion_failure(namespace);
            io::patch_status(api, name, serde_json::json!({ "phase": "Deleting" })).await?;
            tracing::warn!(backup = %name, "batch delete Job failed for this member; backing off");
            Ok(Action::requeue(deletion_requeue(
                DeletionRequeue::JobFailed,
            )))
        }
        // Not (yet) enrolled: decide whether to fire a fresh wave for this repo.
        MemberDisposition::NotAMember { .. } => {
            fire_batch(
                backup, ctx, api, namespace, name, job_ns, repo_ref, repo, &state, &views,
            )
            .await
        }
    }
}

/// §0 upgrade shim: honor a legacy per-CR delete Job from a pre-batch operator.
/// Checks BOTH placements the old [`delete_job_placement`] used — `{name}-delete`
/// in the CR's own namespace (the common non-terminating case), then the capped
/// cross-namespace `{ns}-{name}-delete` in the repository's home namespace (the
/// namespace-deletion cascade). `Some(action)` means a legacy Job exists and this
/// reconcile is fully handled by the shim; `None` hands over to the batch path.
///
/// TODO(one-release): one release after batching ships, remove this adoption
/// shim AND the now-unused per-CR [`super::plan::delete_job_placement`] it stands
/// in for — no operator that has run the batch dispatcher will ever create a
/// `{name}-delete` Job again, so the shim only has to bridge a single in-place
/// upgrade. (Tracked in the mass-deletion release notes; a real GH issue is filed
/// at PR time.)
pub(super) async fn adopt_legacy_delete_job(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    snapshot_id: &str,
    repo: &ResolvedRepository,
) -> Result<Option<Action>> {
    // Location 1: same-namespace `{name}-delete` (the common non-terminating placement).
    if let Some(action) = try_legacy_delete_job(
        backup,
        ctx,
        api,
        namespace,
        name,
        snapshot_id,
        namespace,
        &format!("{name}-delete"),
        false,
    )
    .await?
    {
        return Ok(Some(action));
    }
    // Location 2: cross-namespace cascade `{ns}-{name}-delete` (capped) in the
    // repository's home namespace (namespaced Repository → its ns; ClusterRepository
    // → the operator ns), only when that differs from the CR's own namespace.
    let repo_home = repo
        .repo_namespace
        .as_deref()
        .or(ctx.operator_namespace.as_deref());
    if let Some(home) = repo_home.filter(|h| *h != namespace) {
        let capped = capped_name(&format!("{namespace}-{name}-delete"));
        if let Some(action) = try_legacy_delete_job(
            backup,
            ctx,
            api,
            namespace,
            name,
            snapshot_id,
            home,
            &capped,
            true,
        )
        .await?
        {
            return Ok(Some(action));
        }
    }
    Ok(None)
}

/// GET one legacy delete Job by name in `job_ns` and honor its terminal state with
/// the EXACT pre-batch semantics: succeeded → release the finalizer (+ reap a
/// cross-namespace Job and its work-spec ConfigMap); failed → failure metric,
/// phase `Deleting`, back off 60s; running → poll 15s. `None` when no such Job.
#[allow(clippy::too_many_arguments)]
pub(super) async fn try_legacy_delete_job(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    snapshot_id: &str,
    job_ns: &str,
    job_name: &str,
    cross_namespace: bool,
) -> Result<Option<Action>> {
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), job_ns);
    let Some(job) = job_api.get_opt(job_name).await? else {
        return Ok(None);
    };
    let action = match job_terminal_state(&job) {
        Some(true) => {
            io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
            // A cross-namespace Job is not GC'd with the Snapshot (its owner is the
            // longer-lived repository CR) — reap it and its work-spec ConfigMap now.
            if cross_namespace {
                let _ = job_api.delete(job_name, &DeleteParams::background()).await;
                let cm_api: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), job_ns);
                let _ = cm_api.delete(job_name, &DeleteParams::default()).await;
            }
            ctx.metrics
                .inc_snapshot_deletion(namespace, SnapshotDeletionOutcome::Deleted);
            tracing::info!(backup = %name, %snapshot_id, "snapshot deleted by legacy delete Job; finalizer removed");
            Action::await_change()
        }
        Some(false) => {
            ctx.metrics.inc_snapshot_deletion_failure(namespace);
            io::patch_status(api, name, serde_json::json!({ "phase": "Deleting" })).await?;
            tracing::warn!(backup = %name, "legacy snapshot delete Job failed; backing off");
            Action::requeue(Duration::from_secs(60))
        }
        None => Action::requeue(Duration::from_secs(15)),
    };
    Ok(Some(action))
}
