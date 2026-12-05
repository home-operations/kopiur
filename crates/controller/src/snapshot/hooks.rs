//! The policy's `beforeSnapshot`/`afterSnapshot` hooks (ADR §4.8): each list
//! runs exactly once per Snapshot, gated by its `status.hooks` stamp, and an
//! aborting failure surfaces on `HooksSucceeded=False`.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::snapshot::{PostHookDecision, PostHookPlan, post_hook_decision};
use kopiur_api::{Snapshot, SnapshotPolicy};

use crate::consts::{
    CHECK_QUIESCED_WORKLOAD_ACTION, FIX_HOOK_ACTION, HOOKS_SUCCEEDED_CONDITION,
    POST_HOOKS_ABANDONED_REASON,
};
use crate::context::Context;
use crate::error::Result;
use crate::io;

use super::{Pass, existing_conditions};

/// ADR §4.8: beforeSnapshot hooks (quiesce/flush) run to completion BEFORE the
/// mover Job is created. `status.hooks.preCompletedAt` makes the list run
/// exactly once per Snapshot across requeues and controller restarts — hooks
/// have side effects that must not repeat.
pub(super) async fn run_pre_hooks_once(
    pass: &Pass<'_>,
    config: &SnapshotPolicy,
    owner: &OwnerReference,
) -> Result<Option<Action>> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    pin_hook_plan_once(backup, api, name, config).await?;
    let hook_spec = config.spec.hooks.clone().unwrap_or_default();
    let pre_done = backup
        .status
        .as_ref()
        .and_then(|s| s.hooks.as_ref())
        .and_then(|h| h.pre_completed_at.as_ref())
        .is_some();
    if hook_spec.before_snapshot.is_empty() || pre_done {
        return Ok(None);
    }
    match crate::hooks::run_hooks(
        ctx,
        namespace,
        owner,
        name,
        &hook_spec.before_snapshot,
        crate::hooks::HookPhase::Before,
    )
    .await?
    {
        Some(failure) => fail_for_hook(
            ctx,
            backup,
            api,
            namespace,
            name,
            &failure,
            crate::hooks::HookPhase::Before,
            &config.name_any(),
        )
        .await
        .map(Some),
        None => {
            // Stamped BEFORE the Job exists, so a crash between here and the
            // Job apply re-enters with the gate already closed.
            io::patch_status(
                api,
                name,
                serde_json::json!({
                    "hooks": { "preCompletedAt": chrono::Utc::now().to_rfc3339() }
                }),
            )
            .await?;
            Ok(None)
        }
    }
}

/// Pin the run's hook plan (#829) exactly once, at the launch commit point and
/// BEFORE any `beforeSnapshot` hook runs, deciding BOTH halves of the
/// quiesce/resume pair from the same policy read:
///
/// - `postPlan` ([`PostHookPlan`]): whether the run owes `afterSnapshot` hooks.
///   The end-of-run gate reads this pin instead of the live policy's shape, so
///   a policy that gains hooks later never fires them for this run (and an
///   older terminal Snapshot, which never reached this point, is never armed
///   retroactively).
/// - When the policy has NO `beforeSnapshot` hooks, the `beforeSnapshot` gate
///   is closed in the same patch (`preCompletedAt`). A run can wait across
///   several launch passes (CSI staging) before its mover Job exists; without
///   this, a scale-down hook added during that wait would run on a later pass
///   while the pinned `NotArmed` plan skipped its paired resume, leaving the
///   workload stopped.
///
/// Stamped before the pre-hooks so a pre-hook failure — which ends the run
/// `Failed` — still owes the paired resume.
pub(super) async fn pin_hook_plan_once(
    backup: &Snapshot,
    api: &Api<Snapshot>,
    name: &str,
    config: &SnapshotPolicy,
) -> Result<()> {
    let pinned = backup
        .status
        .as_ref()
        .and_then(|s| s.hooks.as_ref())
        .and_then(|h| h.post_plan);
    if pinned.is_some() {
        return Ok(());
    }
    let patch = hook_plan_patch(config.spec.hooks.as_ref(), &chrono::Utc::now().to_rfc3339());
    io::patch_status(api, name, patch).await
}

/// The status patch [`pin_hook_plan_once`] writes. **Pure.** `now` stamps the
/// vacuously-complete `beforeSnapshot` gate of a policy that has none.
pub(super) fn hook_plan_patch(
    hooks: Option<&kopiur_api::snapshot_policy::Hooks>,
    now: &str,
) -> serde_json::Value {
    let plan = PostHookPlan::for_hooks(hooks);
    let no_pre_hooks = hooks.is_none_or(|h| h.before_snapshot.is_empty());
    if no_pre_hooks {
        serde_json::json!({ "hooks": { "postPlan": plan, "preCompletedAt": now } })
    } else {
        serde_json::json!({ "hooks": { "postPlan": plan } })
    }
}

/// Run the policy's `afterSnapshot` hooks exactly once — and only for a run
/// that owes them ([`post_hook_decision`], #829): the run pinned
/// [`PostHookPlan::Armed`] at launch, and `status.hooks.postCompletedAt` is not
/// yet stamped. The stamp is written AFTER the run **whatever the outcome** —
/// the hooks executed, and their side effects (resume, notify) must not repeat
/// on the next requeue. Returns the aborting failure (and the policy name, for
/// the message), if any.
pub(super) async fn run_post_hooks_once(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
) -> Result<Option<(crate::hooks::HookFailure, String)>> {
    let status = backup.status.as_ref().and_then(|s| s.hooks.as_ref());
    match post_hook_decision(status) {
        PostHookDecision::Done | PostHookDecision::NotOwed => return Ok(None),
        PostHookDecision::Run => {}
    }
    let Some(policy_ref) = backup.spec.policy_ref.as_ref() else {
        // Discovered snapshots have no recipe (and never arm, so never reach here).
        return Ok(None);
    };
    let cfg_ns = policy_ref.namespace.as_deref().unwrap_or(namespace);
    let cfg_api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), cfg_ns);
    let config = cfg_api.get_opt(&policy_ref.name).await?;
    let after = config
        .as_ref()
        .and_then(|c| c.spec.hooks.as_ref())
        .map(|h| h.after_snapshot.as_slice())
        .unwrap_or_default();
    if after.is_empty() {
        // Armed at launch, but the hooks were removed from the policy (or the
        // policy deleted) mid-run. Nothing is left to run — but the run's
        // beforeSnapshot hooks may have quiesced the workload expecting a
        // resume, so say so loudly once, and close the gate so a hook re-added
        // later cannot fire for this long-finished run.
        let msg = abandoned_post_hooks_message(&policy_ref.name, config.is_some());
        tracing::warn!(backup = %name, policy = %policy_ref.name, %msg);
        io::publish_warning_event(
            ctx,
            backup,
            POST_HOOKS_ABANDONED_REASON,
            CHECK_QUIESCED_WORKLOAD_ACTION,
            &msg,
        )
        .await;
        stamp_post_completed(api, name).await?;
        return Ok(None);
    }
    let owner = io::owner_ref_for(backup, "Snapshot")?;
    let failure = crate::hooks::run_hooks(
        ctx,
        namespace,
        &owner,
        name,
        after,
        crate::hooks::HookPhase::After,
    )
    .await?;
    stamp_post_completed(api, name).await?;
    Ok(failure.map(|f| (f, policy_ref.name.clone())))
}

/// Close the `afterSnapshot` gate for good.
async fn stamp_post_completed(api: &Api<Snapshot>, name: &str) -> Result<()> {
    io::patch_status(
        api,
        name,
        serde_json::json!({
            "hooks": { "postCompletedAt": chrono::Utc::now().to_rfc3339() }
        }),
    )
    .await
}

/// The Warning message for an armed run whose `afterSnapshot` hooks vanished
/// mid-run (what happened / why it matters / what to check).
pub(super) fn abandoned_post_hooks_message(policy: &str, policy_exists: bool) -> String {
    let what = if policy_exists {
        format!("SnapshotPolicy {policy} no longer has afterSnapshot hooks")
    } else {
        format!("SnapshotPolicy {policy} no longer exists")
    };
    format!(
        "this run launched with afterSnapshot hooks, but {what}, so none ran; \
         if the policy's beforeSnapshot hooks quiesced or scaled down a workload \
         for this run, resume it by hand"
    )
}

/// Surface an aborting hook failure on the Snapshot: `HooksSucceeded=False` with
/// the actionable message (+ a Warning Event, fired once per real transition via
/// the if-changed guard). `set_failed_phase` additionally moves the phase to
/// `Failed` (the pre-hook / post-hook-after-success paths; the failed-Job path
/// keeps its own `MoverJobFailed` phase write).
#[allow(clippy::too_many_arguments)]
pub(super) async fn patch_hook_failure(
    ctx: &Context,
    backup: &Snapshot,
    api: &Api<Snapshot>,
    name: &str,
    failure: &crate::hooks::HookFailure,
    phase: crate::hooks::HookPhase,
    policy_name: &str,
    set_failed_phase: bool,
) -> Result<()> {
    let msg = failure.condition_message(phase, policy_name);
    let existing = existing_conditions(backup);
    let conditions = io::upsert_condition(
        &existing,
        HOOKS_SUCCEEDED_CONDITION,
        false,
        phase.failed_reason(),
        &msg,
        backup.meta().generation,
    );
    let mut patch = serde_json::json!({ "conditions": conditions });
    if set_failed_phase {
        patch["phase"] = serde_json::json!("Failed");
    }
    let current = serde_json::to_value(&backup.status).ok();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), patch).await?;
    if wrote {
        io::publish_warning_event(ctx, backup, phase.failed_reason(), FIX_HOOK_ACTION, &msg).await;
        tracing::warn!(backup = %name, %msg, "aborting hook failure");
    }
    Ok(())
}

/// Terminal hook failure: surface it, mark the Snapshot `Failed`, and stop until
/// the object changes (one-shot semantics — create a new Snapshot once the
/// policy's hook is fixed).
#[allow(clippy::too_many_arguments)]
pub(super) async fn fail_for_hook(
    ctx: &Context,
    backup: &Snapshot,
    api: &Api<Snapshot>,
    _namespace: &str,
    name: &str,
    failure: &crate::hooks::HookFailure,
    phase: crate::hooks::HookPhase,
    policy_name: &str,
) -> Result<Action> {
    patch_hook_failure(ctx, backup, api, name, failure, phase, policy_name, true).await?;
    Ok(Action::await_change())
}
