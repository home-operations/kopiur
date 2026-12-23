//! The `SnapshotPolicy` deletion cascade — the
//! [`POLICY_CLEANUP_FINALIZER`] body: plan how a policy deletion cascades onto
//! its `Snapshot` children (pure), execute it in bounded passes, and release
//! the finalizer once a pass has nothing left to do.

use kube::api::ListParams;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::PolicyDeletePolicy;
use kopiur_api::snapshot::PrunedBy;
use kopiur_api::{Origin, Snapshot, SnapshotPolicy};

use crate::consts::{CONFIG_LABEL, POLICY_CLEANUP_FINALIZER};
use crate::context::Context;
use crate::error::Result;
use crate::io;
use crate::metrics::PolicyCascadeMode;

/// The plan for cascading a `SnapshotPolicy` deletion onto the `Snapshot` CRs
/// carrying its config label, executed by [`handle_policy_deletion`] (the
/// [`POLICY_CLEANUP_FINALIZER`](crate::consts::POLICY_CLEANUP_FINALIZER) body).
/// **Pure** — no IO, no repository contact of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyCascadePlan {
    /// `PolicyDeletePolicy::Retain`, live children: stamp `pruned-by:
    /// policy-cascade` then delete the CR (the kopia snapshot is NEVER
    /// touched — the stamp is what routes the Snapshot finalizer to
    /// [`crate::snapshot::DeletionPlan::RetainSnapshotOnPolicyDelete`] instead
    /// of a real repository delete, even when the Snapshot's own
    /// `deletionPolicy` is `Delete`).
    pub stamp_and_delete: Vec<String>,
    /// `PolicyDeletePolicy::Retain`, terminating children with NO valid
    /// `pruned-by` stamp: an in-flight external (or breaker-held) deletion,
    /// reclassified into a quiet retain drain by stamping the annotation ONLY
    /// (already terminating — there is nothing left to delete). This is the
    /// finalizer-release guarantee: a breaker-held terminating child must
    /// resolve to "no work" here, or the M3 policy finalizer would wedge
    /// forever waiting on a mass-deletion ack that will never come once the
    /// policy itself is gone.
    pub stamp_only: Vec<String>,
    /// `PolicyDeletePolicy::Delete`, live children: a bare UNSTAMPED delete —
    /// each child's own `deletionPolicy` applies as an ordinary EXTERNAL
    /// deletion, subject to the per-repository mass-deletion breaker. NEVER
    /// stamped: stamping here would launder an external-classified deletion
    /// past the breaker.
    pub delete_only: Vec<String>,
}

/// **Pure.** Decide how a `SnapshotPolicy` deletion cascades onto its
/// `children` `Snapshot` CRs under the policy's effective `mode`
/// ([`kopiur_api::snapshot_policy::effective_on_policy_delete`]).
///
/// Rules, in order:
/// 1. **Origin filter** (exhaustive over [`Origin`], status-first via
///    [`crate::snapshot::resolve_origin`]): `Discovered` is NEVER included in
///    any set — a hand-labeled discovered CR must not churn just because a
///    policy it merely resembles was deleted. `Replicated` and
///    unparseable-origin rows are excluded too (see [`cascade_eligible`]).
///    `Adopted | Scheduled | Manual` are cascaded — all three are
///    operator-managed rows.
/// 2. **Terminating exclusion**: only a child with
///    `metadata.deletionTimestamp.is_none()` (live) may enter
///    `stamp_and_delete` or `delete_only`. A terminating child is handled by
///    `stamp_only` (Retain mode, unstamped) or left alone entirely (every
///    other case) — never re-deleted.
/// 3. **Exhaustive match on `(terminating, mode)`** (2×2, no catch-all):
///    - `(live, Retain)` → `stamp_and_delete`.
///    - `(live, Delete)` → `delete_only`.
///    - `(terminating, Retain)` → `stamp_only` iff no valid `pruned-by` stamp
///      is already present (an already-stamped terminating child is already
///      draining correctly — nothing to do).
///    - `(terminating, Delete)` → nothing (already terminating; `Delete` mode
///      never stamps).
pub fn plan_policy_cascade(children: &[Snapshot], mode: PolicyDeletePolicy) -> PolicyCascadePlan {
    let mut plan = PolicyCascadePlan::default();
    for child in children {
        if cascade_eligible(child) {
            classify_policy_cascade_child(child, mode, &mut plan);
        }
    }
    plan
}

/// Step 1 of [`plan_policy_cascade`]: exhaustive over [`Origin`].
/// `Discovered` is excluded — the operator did not create that kopia snapshot
/// and must never churn it on a policy's say-so. `Replicated` is excluded for
/// the sibling reason: a dest-side copy CR belongs to its
/// `SnapshotReplication` (it carries no `policyRef` and never earns the config
/// label), so no `SnapshotPolicy` deletion may cascade onto it. An
/// unparseable origin marker (`None`) is excluded conservatively — never
/// churn a row this build cannot classify.
fn cascade_eligible(child: &Snapshot) -> bool {
    match crate::snapshot::resolve_origin(child) {
        Some(Origin::Discovered | Origin::Replicated) | None => false,
        Some(Origin::Adopted | Origin::Scheduled | Origin::Manual) => true,
    }
}

/// Steps 2-3 of [`plan_policy_cascade`]: exhaustive over `(terminating,
/// mode)` for one already-eligible child.
fn classify_policy_cascade_child(
    child: &Snapshot,
    mode: PolicyDeletePolicy,
    plan: &mut PolicyCascadePlan,
) {
    let name = child.name_any();
    let terminating = child.metadata.deletion_timestamp.is_some();
    match (terminating, mode) {
        (false, PolicyDeletePolicy::Retain) => plan.stamp_and_delete.push(name),
        (false, PolicyDeletePolicy::Delete) => plan.delete_only.push(name),
        (true, PolicyDeletePolicy::Retain) => {
            if crate::snapshot::pruned_by(child.annotations()).is_none() {
                plan.stamp_only.push(name);
            }
        }
        (true, PolicyDeletePolicy::Delete) => {}
    }
}

/// Cap on combined cascade actions ([`PolicyCascadePlan::stamp_and_delete`] +
/// [`PolicyCascadePlan::stamp_only`] + [`PolicyCascadePlan::delete_only`])
/// executed by [`handle_policy_deletion`] in a single reconcile pass, so a
/// policy with a very large child population can't balloon one reconcile's
/// IO. Each pass re-LISTs and re-plans, so remaining work is simply picked up
/// on the next pass.
const POLICY_CASCADE_BATCH: usize = 50;

/// One pass's execution slice of a [`PolicyCascadePlan`]: which prefix of each
/// set to act on, in preference order (`stamp_and_delete`, then `stamp_only`,
/// then `delete_only`), capped at `cap` combined actions. **Pure** — split out
/// so the batching/ordering itself is unit-tested without a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PolicyCascadeBatch<'a> {
    pub(super) stamp_and_delete: &'a [String],
    pub(super) stamp_only: &'a [String],
    pub(super) delete_only: &'a [String],
}

/// **Pure.** See [`PolicyCascadeBatch`].
pub(super) fn slice_policy_cascade_batch(
    plan: &PolicyCascadePlan,
    cap: usize,
) -> PolicyCascadeBatch<'_> {
    let sd_take = plan.stamp_and_delete.len().min(cap);
    let so_take = plan.stamp_only.len().min(cap - sd_take);
    let do_take = plan.delete_only.len().min(cap - sd_take - so_take);
    PolicyCascadeBatch {
        stamp_and_delete: &plan.stamp_and_delete[..sd_take],
        stamp_only: &plan.stamp_only[..so_take],
        delete_only: &plan.delete_only[..do_take],
    }
}

/// Thin IO: execute one pass's [`slice_policy_cascade_batch`] over `plan`
/// (capped at [`POLICY_CASCADE_BATCH`]). Every step is idempotent and
/// 404-tolerant, so a crash mid-pass simply re-runs safely on the next
/// reconcile. Each set's action is its own tiny helper (complexity ratchet:
/// keeps this orchestrator a flat sequence of calls).
async fn execute_policy_cascade_pass(
    ctx: &Context,
    backup_api: &Api<Snapshot>,
    namespace: &str,
    plan: &PolicyCascadePlan,
) -> Result<()> {
    let batch = slice_policy_cascade_batch(plan, POLICY_CASCADE_BATCH);
    execute_stamp_and_delete(ctx, backup_api, namespace, batch.stamp_and_delete).await?;
    execute_stamp_only(backup_api, namespace, batch.stamp_only).await?;
    execute_delete_only(ctx, backup_api, namespace, batch.delete_only).await?;
    Ok(())
}

/// `PolicyCascadeBatch::stamp_and_delete` half of [`execute_policy_cascade_pass`]:
/// stamp `pruned-by: policy-cascade` then delete (Retain mode).
async fn execute_stamp_and_delete(
    ctx: &Context,
    backup_api: &Api<Snapshot>,
    namespace: &str,
    names: &[String],
) -> Result<()> {
    for cr_name in names {
        io::annotate_then_delete_snapshot(backup_api, cr_name, PrunedBy::PolicyCascade).await?;
        ctx.metrics
            .inc_policy_cascade_children_deleted(namespace, PolicyCascadeMode::Retain);
        tracing::info!(namespace, snapshot = %cr_name, "policy cascade: deleted Snapshot CR, kept its kopia snapshot (Retain)");
    }
    Ok(())
}

/// `PolicyCascadeBatch::stamp_only` half of [`execute_policy_cascade_pass`]:
/// reclassify an in-flight terminating child (no delete — it is already
/// terminating). Not counted by `kopiur_policy_cascade_children_deleted` (see
/// its description) since nothing is deleted here.
async fn execute_stamp_only(
    backup_api: &Api<Snapshot>,
    namespace: &str,
    names: &[String],
) -> Result<()> {
    for cr_name in names {
        io::stamp_pruned_by(backup_api, cr_name, PrunedBy::PolicyCascade).await?;
        tracing::info!(namespace, snapshot = %cr_name, "policy cascade: marked a Snapshot that was already being deleted");
    }
    Ok(())
}

/// `PolicyCascadeBatch::delete_only` half of [`execute_policy_cascade_pass`]:
/// a bare unstamped delete (Delete mode, external classification).
async fn execute_delete_only(
    ctx: &Context,
    backup_api: &Api<Snapshot>,
    namespace: &str,
    names: &[String],
) -> Result<()> {
    for cr_name in names {
        io::delete_snapshot(backup_api, cr_name).await?;
        ctx.metrics
            .inc_policy_cascade_children_deleted(namespace, PolicyCascadeMode::Delete);
        tracing::info!(namespace, snapshot = %cr_name, "policy cascade: deleted Snapshot CR (Delete)");
    }
    Ok(())
}

/// Drive the `SnapshotPolicy` deletion-cascade finalizer body: LIST this
/// policy's `Snapshot` children (by [`CONFIG_LABEL`]), plan the cascade via
/// [`plan_policy_cascade`], execute one pass ([`execute_policy_cascade_pass`]),
/// and release the finalizer once a pass's plan is **entirely empty** (no
/// `stamp_and_delete`, `stamp_only`, or `delete_only` work at all).
///
/// A plan whose ONLY work is `stamp_only` still executes-then-requeues rather
/// than releasing in the same pass: the next pass re-LISTs, observes those
/// children now stamped (so `classify_policy_cascade_child`'s `(terminating,
/// Retain)` arm no longer selects them — a valid `pruned-by` stamp is already
/// present), and its plan is then genuinely empty, releasing at that point.
/// This costs at most one extra ~2s pass and is what keeps a breaker-held
/// terminating child from EVER wedging finalizer removal — M2's planner
/// already guarantees such a child produces no `stamp_and_delete`/`delete_only`
/// work, so this never waits on a mass-deletion ack that will never come once
/// the policy itself is gone.
async fn handle_policy_deletion(
    ctx: &Context,
    api: &Api<SnapshotPolicy>,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> Result<Action> {
    // Nothing to clean up if our finalizer isn't present (e.g. a CR created
    // and deleted before this version's finalizer was ever stamped).
    if !config
        .finalizers()
        .iter()
        .any(|f| f == POLICY_CLEANUP_FINALIZER)
    {
        return Ok(Action::await_change());
    }

    // Central verification Jobs and cache PVCs carry no owner reference (they
    // live in the operator namespace), so the garbage collector never reaches
    // them.
    if let Ok(central) = io::central_namespace(
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    ) {
        let uid = config.uid().unwrap_or_default();
        io::reap_central_policy_jobs(&ctx.client, &central, &uid).await?;
        io::reap_central_policy_cache_pvcs(&ctx.client, &central, &uid).await?;
    }

    let backup_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    let lp = ListParams::default().labels(&policy_children_selector(name));
    let mut children = backup_api.list(&lp).await?.items;
    // The label alone is not proof of ownership (#887: a hashed label value
    // can equal another policy's literal name). This list is DELETED from.
    children.retain(|child| io::ChildOwner::Policy(name).owns(child));
    let mode =
        kopiur_api::snapshot_policy::effective_on_policy_delete(config.spec.deletion.as_ref());
    let plan = plan_policy_cascade(&children, mode);

    if plan.stamp_and_delete.is_empty() && plan.stamp_only.is_empty() && plan.delete_only.is_empty()
    {
        io::remove_finalizer(api, config, POLICY_CLEANUP_FINALIZER).await?;
        tracing::info!(policy = %name, ?mode, "policy deletion cascade complete; finalizer released");
        return Ok(Action::await_change());
    }

    tracing::info!(
        policy = %name,
        ?mode,
        stamp_and_delete = plan.stamp_and_delete.len(),
        stamp_only = plan.stamp_only.len(),
        delete_only = plan.delete_only.len(),
        "policy deletion cascade: executing pass"
    );
    execute_policy_cascade_pass(ctx, &backup_api, namespace, &plan).await?;
    Ok(Action::requeue(std::time::Duration::from_secs(2)))
}

/// `reconcile_inner`'s deletion/finalizer front-matter, extracted to a single
/// call (complexity ratchet: `reconcile_inner` only gains calls). `Some(action)`
/// means the caller must return it immediately without reconciling further;
/// `None` means the policy is live and finalized — proceed as normal.
pub(super) async fn handle_policy_lifecycle(
    ctx: &Context,
    api: &Api<SnapshotPolicy>,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> Result<Option<Action>> {
    if config.metadata.deletion_timestamp.is_some() {
        return Ok(Some(
            handle_policy_deletion(ctx, api, config, namespace, name).await?,
        ));
    }
    // Ensure the cleanup finalizer before anything else runs, so the deletion
    // branch above is guaranteed to observe it later.
    if io::ensure_finalizer(api, config, POLICY_CLEANUP_FINALIZER).await? {
        return Ok(Some(Action::requeue(std::time::Duration::from_secs(1))));
    }
    Ok(None)
}

/// The label selector for a policy's `Snapshot` children: [`CONFIG_LABEL`] =
/// [`kopiur_api::naming::label_value`] of the policy name, what every writer
/// stamps (#887). **Pure.**
pub(super) fn policy_children_selector(policy: &str) -> String {
    kopiur_api::naming::name_label_selector(CONFIG_LABEL, policy)
}
