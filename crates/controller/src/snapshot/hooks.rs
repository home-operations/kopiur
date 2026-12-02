//! The policy's `beforeSnapshot`/`afterSnapshot` hooks (ADR §4.8): each list
//! runs exactly once per Snapshot, gated by its `status.hooks` stamp, and an
//! aborting failure surfaces on `HooksSucceeded=False`.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::{Snapshot, SnapshotPolicy};

use crate::consts::{FIX_HOOK_ACTION, HOOKS_SUCCEEDED_CONDITION};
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

/// Fetch the Snapshot's recipe and run its `afterSnapshot` hooks exactly once,
/// gated by `status.hooks.postCompletedAt`. The stamp is written AFTER the run
/// **whatever the outcome** — the hooks executed, and their side effects
/// (resume, notify) must not repeat on the next requeue. Returns the aborting
/// failure (and the policy name, for the message), if any.
pub(super) async fn run_post_hooks_once(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
) -> Result<Option<(crate::hooks::HookFailure, String)>> {
    if backup
        .status
        .as_ref()
        .and_then(|s| s.hooks.as_ref())
        .and_then(|h| h.post_completed_at.as_ref())
        .is_some()
    {
        return Ok(None);
    }
    let Some(policy_ref) = backup.spec.policy_ref.as_ref() else {
        // Discovered snapshots have no recipe (and never reach this path).
        return Ok(None);
    };
    let cfg_ns = policy_ref.namespace.as_deref().unwrap_or(namespace);
    let cfg_api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), cfg_ns);
    let Some(config) = cfg_api.get_opt(&policy_ref.name).await? else {
        // The recipe is gone (namespace teardown, manual delete) — nothing to run.
        tracing::warn!(
            backup = %name,
            policy = %policy_ref.name,
            "skipping afterSnapshot hooks: the SnapshotPolicy no longer exists"
        );
        return Ok(None);
    };
    let hooks = config.spec.hooks.clone().unwrap_or_default();
    if hooks.after_snapshot.is_empty() {
        return Ok(None);
    }
    let owner = io::owner_ref_for(backup, "Snapshot")?;
    let failure = crate::hooks::run_hooks(
        ctx,
        namespace,
        &owner,
        name,
        &hooks.after_snapshot,
        crate::hooks::HookPhase::After,
    )
    .await?;
    io::patch_status(
        api,
        name,
        serde_json::json!({
            "hooks": { "postCompletedAt": chrono::Utc::now().to_rfc3339() }
        }),
    )
    .await?;
    Ok(failure.map(|f| (f, config.name_any())))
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
