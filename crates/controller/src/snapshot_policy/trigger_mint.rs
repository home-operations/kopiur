//! The `spec.trigger.manual` pass (#871), the IO half: expand the token's cells
//! (the same PVC match + `expand_sources` + `mint_cells` the schedule uses),
//! run the pure [`trigger_plan`], server-side apply the children it asks for,
//! and publish the token's two Events (one `Normal` when its run starts, one
//! `Warning` when it fails). The resulting `status.trigger` is written by the
//! caller in the pass's single final status write.

use chrono::Utc;
use kube::Api;

use kopiur_api::consts::TRIGGERED_RUN_FAILED_REASON;
use kopiur_api::snapshot_policy::TriggerStatus;
use kopiur_api::{Snapshot, SnapshotPolicy};

use super::reconcile::PolicyPass;
use super::trigger::{
    TriggerPlan, current_token, plan_for_expansion, trigger_base_name, trigger_cells,
    trigger_child, trigger_failed, trigger_needs_cells, trigger_started,
};
use super::trigger_gate::trigger_gate;
use crate::consts::{
    CHANGE_TRIGGER_TOKEN_ACTION, TRACK_TRIGGERED_RUN_ACTION, TRIGGERED_RUN_STARTED_REASON,
};
use crate::error::Result;
use crate::io;
use crate::run_outcome::TriggerGate;

/// Run this pass's trigger step and return the `status.trigger` to write
/// (`None` ⇒ leave the recorded one as history).
///
/// `runnable`: every repository the policy targets is ready (a suspended
/// policy never reaches here — see [`super::trigger::parked_trigger_status`]).
/// `children`: the policy's CONFIG_LABEL LIST for this pass.
///
/// The PVC LIST behind the cells runs only while a token is set, not yet
/// terminal, and the policy can run. A failure to LIST fails the pass (the
/// reconcile error is surfaced as a Warning Event and retried). A failure to
/// EXPAND the sources is permanent, so it refuses the token `Failed`
/// ([`plan_for_expansion`]) instead of failing every pass forever.
pub(super) async fn run_trigger_pass(
    pass: &PolicyPass<'_>,
    runnable: bool,
    children: &[Snapshot],
) -> Result<Option<TriggerStatus>> {
    let config = pass.config;
    let Some((token, recorded)) = current_token(config) else {
        return Ok(None);
    };
    // A PVC LIST failure is transient and fails the pass (retried); an
    // expansion error is a permanent spec problem and refuses the token
    // instead (see `plan_for_expansion`).
    let cells = match runnable && trigger_needs_cells(config) {
        true => {
            let matched = crate::expand::match_pvcs(&pass.ctx.client, config).await?;
            kopiur_api::expand::expand_sources(config, &trigger_base_name(config, token), &matched)
                .map(|members| trigger_cells(config, token, members))
                .map_err(|e| e.to_string())
        }
        false => Ok(Vec::new()),
    };
    let expand_error = cells.as_ref().err().cloned();
    if let Some(e) = &expand_error {
        tracing::warn!(
            policy = %pass.name,
            error = %e,
            "spec.trigger.manual: the policy's sources could not be expanded, so the token is \
             refused (Failed); fix the sources, then set a new token"
        );
    }
    let plan = plan_for_expansion(config, runnable, cells, children, Utc::now());
    let started = match &plan {
        TriggerPlan::Mint { cells, .. } => {
            apply_children(pass, token, cells).await?;
            // Once per token: a later pass applying a still-never-observed
            // child (recorded phase already Running) is not a new start.
            !trigger_started(recorded.and_then(|r| r.phase.as_ref()))
        }
        TriggerPlan::Idle
        | TriggerPlan::Wait { .. }
        | TriggerPlan::Track { .. }
        | TriggerPlan::Refused { .. } => false,
    };
    let status = plan.status().cloned();
    if let Some(status) = &status {
        let cause = expand_error.as_deref();
        publish_transitions(pass, token, recorded, status, children, started, cause).await;
    }
    Ok(status)
}

/// Server-side apply each cell's child. Idempotent by name; a child is only
/// planned when it has never been observed and is absent from this pass's
/// LIST, so it does not apply into a terminating twin the LIST can see. The
/// LIST may lag the apiserver by a moment; should it miss a twin, the apply
/// converges on the existing object by name rather than creating a second.
/// The child carries NO ownerRef (see [`trigger_child`]): garbage collection
/// must never be able to delete a backup behind the policy's
/// `onPolicyDelete` cascade.
async fn apply_children(
    pass: &PolicyPass<'_>,
    token: &str,
    cells: &[kopiur_api::expand::MintCell],
) -> Result<()> {
    let api: Api<Snapshot> = Api::namespaced(pass.ctx.client.clone(), &pass.namespace);
    for cell in cells {
        let child = trigger_child(pass.config, token, cell);
        io::apply(&api, &cell.name, &child).await?;
        tracing::info!(
            policy = %pass.name,
            backup = %cell.name,
            deletion_policy = ?pass.config.spec.default_deletion_policy,
            "created Snapshot for spec.trigger.manual"
        );
    }
    Ok(())
}

/// The token's two transition-gated Events: `Normal` on the pass that first
/// creates its Snapshots, `Warning` on the pass it turns `Failed` (the phase is
/// pinned after that). The gate is the RECORDED status, written by the caller
/// after this returns: if that status write conflicts and the pass is retried,
/// the next pass still sees the old phase, so either Event may be emitted one
/// more time. It never repeats beyond that.
async fn publish_transitions(
    pass: &PolicyPass<'_>,
    token: &str,
    recorded: Option<&TriggerStatus>,
    status: &TriggerStatus,
    children: &[Snapshot],
    started: bool,
    cause: Option<&str>,
) {
    let config: &SnapshotPolicy = pass.config;
    if started {
        io::publish_normal_event(
            pass.ctx,
            config,
            TRIGGERED_RUN_STARTED_REASON,
            TRACK_TRIGGERED_RUN_ACTION,
            &format!(
                "spec.trigger.manual token {token:?} started: one Snapshot per (repository x \
                 source) cell, {} in all ({}). Progress is in status.trigger.",
                status.snapshots.len(),
                status.snapshots.join(", ")
            ),
        )
        .await;
    }
    let newly_failed = trigger_failed(status.phase.as_ref())
        && !trigger_failed(recorded.and_then(|r| r.phase.as_ref()));
    if !newly_failed {
        return;
    }
    let mut why = match trigger_gate(config.spec.trigger.as_ref(), Some(status), children) {
        TriggerGate::Failed(why) => why,
        TriggerGate::Clear | TriggerGate::InProgress(_) | TriggerGate::HeldNoSources => {
            String::from("see status.trigger")
        }
    };
    if let Some(cause) = cause {
        why.push_str(&format!(" (cause: {cause})"));
    }
    io::publish_warning_event(
        pass.ctx,
        config,
        TRIGGERED_RUN_FAILED_REASON,
        CHANGE_TRIGGER_TOKEN_ACTION,
        &format!(
            "The run for spec.trigger.manual token {token:?} failed: {why}. It is never \
             retried automatically. Fix: correct the cause, then change spec.trigger.manual \
             to retry."
        ),
    )
    .await;
}
