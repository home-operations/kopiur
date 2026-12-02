//! The finalizer-driven deletion path: execute the decided [`DeletionPlan`]
//! (delete, retain, hold, or orphan the kopia snapshot), then release the
//! finalizer.

use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::common::RepositoryRef;
use kopiur_api::{DeletionPolicy, Snapshot};

use crate::metrics::SnapshotDeletionOutcome;

use crate::consts::{
    ACKNOWLEDGE_MASS_DELETION_ACTION, DELETION_HELD_CONDITION, ENABLE_POLICY_CASCADE_ACTION,
    ENABLE_SCHEDULE_CASCADE_ACTION, MASS_DELETION_ACKNOWLEDGED_REASON,
    SKIP_SNAPSHOT_CLEANUP_ANNOTATION, SNAPSHOT_CLEANUP_FINALIZER, SNAPSHOT_DELETION_HELD_REASON,
    SNAPSHOT_RETAINED_ON_POLICY_DELETE_REASON, SNAPSHOT_RETAINED_ON_SCHEDULE_DELETE_REASON,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};

use super::{
    DeletionDecision, DeletionOutcome, DeletionPlan, DeletionRequeue, HoldContext,
    STAGE_CLEANUP_RETRY, StageScope, cleanup_stage, delete_central_jobs, deletion_requeue,
    drive_batch_deletion, existing_conditions, gather_deletion_facts, has_stage,
    mass_deletion_hold_message, pin_may_be_unseen, pinned_repository_ref,
    policy_cascade_retained_message, resolve_recipe, schedule_cascade_retained_message,
    settle_job_before_stage_cleanup, should_emit_held_event,
};

/// Execute the deletion plan (the tested [`plan_deletion`] decision, assembled
/// by [`gather_deletion_facts`]) against the cluster, then remove the finalizer
/// when cleanup completes.
pub(super) async fn handle_deletion(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    policy: DeletionPolicy,
) -> Result<Action> {
    // Nothing to clean up if our finalizer isn't present.
    if !backup
        .finalizers()
        .iter()
        .any(|f| f == SNAPSHOT_CLEANUP_FINALIZER)
    {
        return Ok(Action::await_change());
    }

    let uid = backup.uid().unwrap_or_default();
    let cached_site = io::MoverSite::pinned(
        backup.status.as_ref().and_then(|s| s.job.as_ref()),
        namespace,
        name,
    );
    // The deletion can reach the cache before this run's own central pin does.
    // Releasing the finalizer on that view would strand the central Job and
    // staged PVC, which nothing else reaps, so an unpinned view of a run that
    // could have been launching is confirmed against the API server first.
    let site = match &cached_site {
        io::MoverSite::InNamespace
            if pin_may_be_unseen(backup.status.as_ref().and_then(|s| s.phase.as_ref())) =>
        {
            match api.get_opt(name).await? {
                Some(live) => io::MoverSite::pinned(
                    live.status.as_ref().and_then(|s| s.job.as_ref()),
                    namespace,
                    name,
                ),
                None => return Ok(Action::await_change()),
            }
        }
        io::MoverSite::InNamespace | io::MoverSite::Central(_) => cached_site,
    };
    // A central mover Job has no owner reference for the garbage collector to
    // follow, so it goes here (its pods cascade with it). It goes BEFORE the
    // stage: a Job that still exists would replace the pod the stage cleanup
    // deletes, and the stage cleanup may return early to come back.
    delete_central_jobs(ctx, backup, &site, namespace, name, &uid).await?;
    // Reap any CSI staging objects (with the Retain→Delete PV patch) before the kopia
    // snapshot-deletion plan runs. OwnerRef GC removes the staged PVC/VolumeSnapshot when
    // the CR is deleted, but it can't flip a Retain PV's reclaim policy — so do it here.
    if has_stage(backup, &site) {
        // An in-namespace Job is only garbage-collected once this Snapshot is
        // gone. Until then a live one replaces the pod the cleanup deletes, so
        // it goes first too.
        let detach = settle_job_before_stage_cleanup(ctx, &site, namespace, name, &uid).await;
        let scope = StageScope {
            ctx,
            backup,
            namespace,
            name,
            site: &site,
            uid: &uid,
        };
        let stage = cleanup_stage(&scope, detach).await?;
        if stage == io::StageCleanup::Retry {
            return Ok(Action::requeue(STAGE_CLEANUP_RETRY));
        }
    }

    // Namespace-deletion cascade (ADR-0005 §5): if the owning namespace is being torn
    // down, the repository's `onNamespaceDelete` decides. Default `Orphan` keeps
    // off-site history (a `kubectl delete ns` must not be a data-loss event); only an
    // explicit `Delete` cascades to the per-Snapshot plan. On a transient read error
    // fall back to the per-Snapshot plan (`unwrap_or(false)` = NOT terminating): a
    // single delete still works, and the namespace-cascade case re-evaluates on the
    // next pass once the read succeeds. This is the SAME direction the peer-driven
    // batch path takes for an unreadable namespace ([`resolve_terminating_namespaces`]
    // routes `Err` into `unreadable`, which never counts as terminating for
    // plan/count) — so an unreadable namespace never turns a Retain into a delete on
    // either path.
    let ns_terminating = io::namespace_is_terminating(&ctx.client, namespace)
        .await
        .unwrap_or(false);

    let decision = match gather_deletion_facts(ctx, backup, namespace, policy, ns_terminating)
        .await?
    {
        DeletionOutcome::StoresNotSynced => {
            tracing::info!(backup = %name, "snapshot store not synced yet; deferring deletion (no destructive work)");
            return Ok(Action::requeue(Duration::from_secs(15)));
        }
        DeletionOutcome::Decided(d) => *d,
    };
    tracing::info!(plan = ?decision.plan, backup = %name, ns_terminating, "executing backup deletion plan");

    execute_deletion_plan(decision, backup, ctx, api, namespace, name, ns_terminating).await
}

/// Dispatch the tested [`plan_deletion`] decision to its executor. Extracted
/// from [`handle_deletion`] to keep that function under the
/// cognitive-complexity ratchet — every arm here is pure dispatch (no new
/// decision logic; the decision itself is `plan_deletion`'s job).
pub(super) async fn execute_deletion_plan(
    decision: DeletionDecision,
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    ns_terminating: bool,
) -> Result<Action> {
    let DeletionDecision {
        plan,
        resolved,
        hold,
    } = decision;
    match plan {
        DeletionPlan::DeleteSnapshot => {
            execute_delete_snapshot(backup, ctx, api, namespace, name, ns_terminating, resolved)
                .await
        }
        DeletionPlan::RetainSnapshot => {
            io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
            ctx.metrics
                .inc_snapshot_deletion(namespace, SnapshotDeletionOutcome::Retained);
            Ok(Action::await_change())
        }
        DeletionPlan::OrphanSnapshot => {
            orphan_snapshot(
                backup,
                ctx,
                api,
                namespace,
                name,
                &format!(
                    "Snapshot {name} removed without deleting its kopia snapshot (deletionPolicy \
                     or skip annotation)"
                ),
            )
            .await
        }
        DeletionPlan::RetainSnapshotOnScheduleDelete => {
            retain_on_schedule_delete(ctx, api, backup, namespace, name).await
        }
        DeletionPlan::RetainSnapshotOnPolicyDelete => {
            retain_on_policy_delete(ctx, api, backup, namespace, name).await
        }
        DeletionPlan::HoldSnapshotDeletion => hold_deletion(ctx, api, backup, name, hold).await,
    }
}

/// The [`DeletionPlan::DeleteSnapshot`] executor: no recorded kopia snapshot →
/// just release the finalizer; otherwise resolve the repository and hand off to
/// the per-repository BATCH delete dispatcher ([`drive_batch_deletion`]), which
/// coalesces many members into one mover Job (or orphans, when no surviving
/// namespace can host it). Extracted from `handle_deletion` to keep that
/// dispatcher under the complexity ratchet.
pub(super) async fn execute_delete_snapshot(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    ns_terminating: bool,
    resolved: Option<Result<(RepositoryRef, ResolvedRepository)>>,
) -> Result<Action> {
    let Some(id) = backup
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .map(|s| s.kopia_snapshot_id.clone())
    else {
        // No snapshot was ever recorded: nothing to delete in the repo.
        io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
        return Ok(Action::await_change());
    };
    // A repo-resolution blocker on the DELETION path (the CA ConfigMap reaped
    // by namespace teardown, a vanished credential dependency) wedges the
    // finalizer, so it must carry the stuck-finalizer escape hatch (#255).
    let (repo_ref, repo) = match resolved {
        Some(r) => r.map_err(|e| hint_deletion_blocker(e, namespace, name))?,
        // Unreachable by construction (plan=Delete implies the resolution ran);
        // resolve again rather than panic.
        None => resolve_repo_for_deletion(ctx, backup, namespace)
            .await
            .map_err(|e| hint_deletion_blocker(e, namespace, name))?,
    };
    drive_batch_deletion(
        backup,
        ctx,
        api,
        namespace,
        name,
        &id,
        ns_terminating,
        &repo_ref,
        &repo,
    )
    .await
}

/// Executor for [`DeletionPlan::RetainSnapshotOnScheduleDelete`]: the cascade
/// guard fired (owning `SnapshotSchedule` gone/replaced, `onScheduleDelete:
/// Retain`, effective policy was `Delete`). Release the finalizer WITHOUT
/// contacting the repository (same as `RetainSnapshot`), bump the
/// cascade-retained counter (the SINGLE increment point for both counters), and
/// emit ONE Warning event saying what happened, why, and how to opt into
/// cascading deletes.
pub(super) async fn retain_on_schedule_delete(
    ctx: &Context,
    api: &Api<Snapshot>,
    backup: &Snapshot,
    namespace: &str,
    name: &str,
) -> Result<Action> {
    ctx.metrics.inc_snapshot_cascade_retained(namespace);
    io::publish_warning_event(
        ctx,
        backup,
        SNAPSHOT_RETAINED_ON_SCHEDULE_DELETE_REASON,
        ENABLE_SCHEDULE_CASCADE_ACTION,
        &schedule_cascade_retained_message(namespace, name),
    )
    .await;
    io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
    Ok(Action::await_change())
}

/// Executor for [`DeletionPlan::RetainSnapshotOnPolicyDelete`]: this Snapshot
/// carries a `policy-cascade` prune stamp (its owning `SnapshotPolicy` was
/// deleted under `onPolicyDelete: Retain`) and its own effective
/// `deletionPolicy` is `Delete`. Release the finalizer WITHOUT contacting the
/// repository (same as `RetainSnapshot`), bump the policy-cascade-retained
/// counter (the SINGLE increment point for both counters), and emit ONE
/// Warning event saying what happened, why, and how to opt into cascading
/// deletes. Mirrors [`retain_on_schedule_delete`] exactly in shape.
pub(super) async fn retain_on_policy_delete(
    ctx: &Context,
    api: &Api<Snapshot>,
    backup: &Snapshot,
    namespace: &str,
    name: &str,
) -> Result<Action> {
    ctx.metrics.inc_snapshot_policy_cascade_retained(namespace);
    let snapshot_recorded = backup
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .is_some();
    io::publish_warning_event(
        ctx,
        backup,
        SNAPSHOT_RETAINED_ON_POLICY_DELETE_REASON,
        ENABLE_POLICY_CASCADE_ACTION,
        &policy_cascade_retained_message(namespace, name, snapshot_recorded),
    )
    .await;
    io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
    Ok(Action::await_change())
}

/// Executor for [`DeletionPlan::HoldSnapshotDeletion`]: the mass-deletion breaker
/// tripped. Do NO delete work and KEEP the finalizer. One status patch combines
/// `phase: Deleting` with an upserted `DeletionHeld=True` condition (sourced LIVE
/// to avoid clobbering a concurrent condition writer, written via
/// `patch_status_if_changed` for hot-loop hygiene). The message carries the
/// pending count vs. threshold, the repository, the EXACT ack command, and the
/// per-CR escape hatch. The Warning event fires ONLY on the transition into held.
/// Requeue on the long `Held` cadence; the repo ack re-enqueues this CR to drain.
pub(super) async fn hold_deletion(
    ctx: &Context,
    api: &Api<Snapshot>,
    backup: &Snapshot,
    name: &str,
    hold: Option<HoldContext>,
) -> Result<Action> {
    // Source conditions LIVE — the deletion path is a second condition writer, so
    // building from the start-of-reconcile copy could clobber a concurrent write.
    let Some(live) = io::live_conditions_source(api, name, backup).await else {
        // 404: the CR is already gone — nothing to hold.
        return Ok(Action::await_change());
    };
    let existing = existing_conditions(&live);
    let message = match &hold {
        Some(h) => mass_deletion_hold_message(&h.repo_ref, h.pending, h.threshold, &h.ack_value),
        // Defensive: a Hold plan always carries context (see `gather_deletion_facts`).
        None => "this snapshot's deletion is held by mass-deletion protection. Fix: set the \
                 `allow-mass-deletion` annotation on the repository, or `skip-snapshot-cleanup` on \
                 the Snapshot to remove it without deleting."
            .to_string(),
    };
    // Transition-only event: fire only when the condition was not already True.
    let emit = should_emit_held_event(&existing);
    let conditions = io::upsert_gate(
        &existing,
        &kopiur_api::gates::DELETION_HELD_GATE,
        &message,
        backup.meta().generation,
    );
    let current = serde_json::to_value(&live.status).ok();
    io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "phase": "Deleting", "conditions": conditions }),
    )
    .await?;
    if emit {
        io::publish_warning_event(
            ctx,
            backup,
            SNAPSHOT_DELETION_HELD_REASON,
            ACKNOWLEDGE_MASS_DELETION_ACTION,
            &message,
        )
        .await;
    }
    Ok(Action::requeue(deletion_requeue(DeletionRequeue::Held)))
}

/// If the `Snapshot` currently carries `DeletionHeld=True`, return the conditions
/// array with it flipped to `False`/`Acknowledged` — to fold into the SAME status
/// patch that moves a previously-held deletion forward. `None` when it was never
/// held, so the common (never-held) delete path adds no condition churn.
pub(super) fn cleared_held_conditions(backup: &Snapshot) -> Option<Vec<Condition>> {
    let existing = existing_conditions(backup);
    let held = existing
        .iter()
        .any(|c| c.type_ == DELETION_HELD_CONDITION && c.status == "True");
    held.then(|| {
        io::upsert_condition(
            &existing,
            DELETION_HELD_CONDITION,
            false,
            MASS_DELETION_ACKNOWLEDGED_REASON,
            "mass deletion was acknowledged; deleting",
            backup.meta().generation,
        )
    })
}

/// Release the finalizer WITHOUT contacting the repository: record the orphan
/// metric, emit a `SnapshotOrphaned` event carrying `note` (why, and how to clean
/// up manually if unwanted), and remove the finalizer.
pub(super) async fn orphan_snapshot(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    note: &str,
) -> Result<Action> {
    tracing::info!(backup = %name, note, "orphaning snapshot; releasing finalizer");
    ctx.metrics.inc_orphaned_snapshot(namespace);
    // Also record it on the unified deletion-outcome counter (single increment
    // point per outcome); the existing orphan gauge keeps its own site above.
    ctx.metrics
        .inc_snapshot_deletion(namespace, SnapshotDeletionOutcome::Orphaned);
    io::publish_normal_event(ctx, backup, "SnapshotOrphaned", "Orphan", note).await;
    io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
    Ok(Action::await_change())
}

/// Resolve the repository the deletion path must talk to WITHOUT requiring the
/// recipe to still exist: prefer the ref pinned into `status.resolved.repository`
/// at run time (ADR §3.4), falling back to the live recipe for a `Snapshot` that
/// never ran. The namespace-deletion cascade depends on this — resolving via the
/// recipe alone silently degraded an opted-in `onNamespaceDelete: Delete` to an
/// orphan whenever the namespace reaper got to the `SnapshotPolicy` first.
///
/// DELIBERATELY live-API (audit C7, #382 M2): this is the deletion/finalizer
/// path feeding the mass-deletion breaker (`mass_deletion_ack`,
/// `deletionProtection`), so it calls the live [`io::resolve_repository_ref`] /
/// [`resolve_recipe`] — never the `_cached` variants — or an ack drain could
/// regress from immediate to the reflector's staleness window.
pub(super) async fn resolve_repo_for_deletion(
    ctx: &Context,
    backup: &Snapshot,
    namespace: &str,
) -> Result<(RepositoryRef, ResolvedRepository)> {
    if let Some(pinned) = backup
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.as_ref())
    {
        let repo = io::resolve_repository_ref(
            &ctx.client,
            pinned,
            namespace,
            ctx.operator_namespace.as_deref(),
        )
        .await?;
        return Ok((pinned.clone(), repo));
    }
    let (config, effective_repo, repo) = resolve_recipe(ctx, backup, namespace).await?;
    let config_ns = config.namespace().unwrap_or_else(|| namespace.to_string());
    Ok((pinned_repository_ref(&effective_repo, &config_ns), repo))
}

/// Append the deletion-path escape hatch to a credentials error message.
///
/// `resolve_mover_creds`'s messages are shared by every mover, so they cannot name a
/// remedy that exists only for a `Snapshot`'s finalizer. Here they can — and must: on
/// this path a credential error does not merely fail a run, it blocks the CR from being
/// deleted at all, and the user is owed the way out (#255).
///
/// This covers the residue the pin deliberately does not: `credentialProjection.allowed`
/// is resolved from the LIVE repository, so an owner who revokes it — or deletes the
/// `ClusterRepository` outright — still denies projection, correctly. Honoring a revoked
/// consent on the strength of a stale pin would be worse than a stuck finalizer; naming
/// the escape hatch is the right answer instead.
pub(super) fn stuck_finalizer_hint(msg: &str, namespace: &str, name: &str) -> String {
    format!(
        "{msg} Until then, Snapshot `{namespace}/{name}` stays terminating (finalizer \
         `{SNAPSHOT_CLEANUP_FINALIZER}`). To remove it without deleting the kopia snapshot, \
         annotate the Snapshot `{SKIP_SNAPSHOT_CLEANUP_ANNOTATION}: \"true\"`."
    )
}

/// Enrich a deletion-path blocker with the stuck-finalizer escape hatch
/// ([`stuck_finalizer_hint`]), preserving the error's variant (and therefore
/// its retry class).
///
/// Two dependency shapes can be deleted out from under a terminating
/// `Snapshot` and silently wedge its finalizer: the credential Secret
/// ([`Error::MissingDependency`], #255) and — since `tls.caBundleRef` — the CA
/// ConfigMap ([`Error::MissingCaBundle`]), which namespace teardown reaps just
/// like the Secret. Both must carry the way out; anything else passes through
/// untouched.
pub(crate) fn hint_deletion_blocker(e: Error, namespace: &str, name: &str) -> Error {
    match e {
        Error::MissingDependency(m) => {
            Error::MissingDependency(stuck_finalizer_hint(&m, namespace, name))
        }
        Error::MissingCaBundle(m) => {
            Error::MissingCaBundle(stuck_finalizer_hint(&m, namespace, name))
        }
        other => other,
    }
}
