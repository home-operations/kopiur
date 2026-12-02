//! The staged-source cleanup and controller-stamped failure tails the Snapshot
//! reconcile repeats at its terminal arms.
//!
//! Every helper here is a straight extraction: the `has_stage` gating of each
//! call site is preserved by choosing [`cleanup_stage`] (ungated) or
//! [`cleanup_stage_if_any`] (gated) at the site, never inside a shared body.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use kopiur_api::{Snapshot, SnapshotPhase};
use kube::ResourceExt;
use kube::api::{Api, DeleteParams};
use kube::runtime::controller::Action;

use super::{
    STAGE_CLEANUP_RETRY, backup_policy, capture_job, has_stage, snapshot_ready_status,
    staged_teardown_ready, with_stage_retry,
};
use crate::context::Context;
use crate::error::Result;
use crate::io;

/// Requeue after a controller-stamped terminal failure whose Job was deleted
/// and whose stage was reaped (or is being retried via [`with_stage_retry`]).
pub(super) const ABORTED_RUN_REQUEUE: Duration = Duration::from_secs(120);

/// Requeue while a terminal run's Job is still Active: the owned-Job watch
/// re-triggers on Complete, this is the backstop for a missed event.
const TEARDOWN_JOB_ACTIVE_REQUEUE: Duration = Duration::from_secs(15);

/// The Snapshot, and the mover site its staged objects live on, that a cleanup
/// acts on. Borrowed; built once per reconcile path.
pub(super) struct StageScope<'a> {
    pub(super) ctx: &'a Context,
    pub(super) backup: &'a Snapshot,
    pub(super) namespace: &'a str,
    pub(super) name: &'a str,
    pub(super) site: &'a io::MoverSite,
    pub(super) uid: &'a str,
}

/// Reap the run's staged source objects, UNGATED: issued even when
/// [`has_stage`] says no, for the sites whose `backup` may predate the
/// `staged` stamp (staging failure) or that gate on their own (deletion).
pub(super) async fn cleanup_stage(
    scope: &StageScope<'_>,
    gate: io::DetachGate,
) -> Result<io::StageCleanup> {
    io::cleanup_staged_source(
        &scope.ctx.client,
        scope.namespace,
        scope.name,
        scope
            .backup
            .spec
            .source
            .as_ref()
            .and_then(|s| s.group.as_ref()),
        scope.site,
        scope.uid,
        gate,
    )
    .await
}

/// [`cleanup_stage`] gated on [`has_stage`]: a run that cannot have staged
/// objects (Direct, or never stamped) answers [`io::StageCleanup::Complete`]
/// without an API call.
pub(super) async fn cleanup_stage_if_any(
    scope: &StageScope<'_>,
    gate: io::DetachGate,
) -> Result<io::StageCleanup> {
    if has_stage(scope.backup, scope.site) {
        cleanup_stage(scope, gate).await
    } else {
        Ok(io::StageCleanup::Complete)
    }
}

/// The steady-state stage reap of a terminal (Succeeded / Failed) run: gated on
/// [`has_stage`] and on the mover Job being terminal-or-gone (#103 — reaping
/// under an Active Job strands an unschedulable replacement pod).
///
/// `Some(action)` means the caller returns it now (Job still Active, or the
/// cleanup has to come back); `None` means the stage is settled.
pub(super) async fn terminal_stage_teardown(scope: &StageScope<'_>) -> Result<Option<Action>> {
    if !has_stage(scope.backup, scope.site) {
        return Ok(None);
    }
    let job_api: Api<Job> = Api::namespaced(
        scope.ctx.client.clone(),
        scope.site.namespace(scope.namespace),
    );
    let job = capture_job(&job_api, scope.site, scope.name, scope.uid).await?;
    if !staged_teardown_ready(job.as_ref()) {
        return Ok(Some(Action::requeue(TEARDOWN_JOB_ACTIVE_REQUEUE)));
    }
    match cleanup_stage(scope, io::DetachGate::Enforce).await? {
        io::StageCleanup::Retry => Ok(Some(Action::requeue(STAGE_CLEANUP_RETRY))),
        io::StageCleanup::Complete => Ok(None),
    }
}

/// Stamp a controller-detected terminal failure (`phase: Failed`,
/// `Stalled=True`) and count it once. The write sets `Stalled=True`, so the
/// follow-up `TerminalFailed` reconcile does not re-count it.
pub(super) async fn stamp_controller_failure(
    scope: &StageScope<'_>,
    api: &Api<Snapshot>,
    reason: &str,
    message: &str,
) -> Result<()> {
    io::patch_status(
        api,
        scope.name,
        snapshot_ready_status(scope.backup, SnapshotPhase::Failed, reason, message),
    )
    .await?;
    scope.ctx.metrics.inc_snapshot_completed(
        "failed",
        scope.namespace,
        backup_policy(scope.backup),
    );
    Ok(())
}

/// Delete an aborted run's mover Job *and its pod* (Background cascade, so the
/// kubelet stops retrying now), then reap the staged objects.
///
/// The delete is BEST-EFFORT: an error must not abort this pass, or the stage
/// cleanup would be skipped and never retried (follow-up reconciles route to
/// `TerminalFailed`). A Job that could not be deleted may replace its pod, so
/// the cleanup then does not wait for a detach.
pub(super) async fn abort_job_and_reap_stage(
    scope: &StageScope<'_>,
    job_api: &Api<Job>,
    job: &Job,
) -> Result<Action> {
    let job_deleted = job_api
        .delete(&job.name_any(), &DeleteParams::background())
        .await;
    let stage = cleanup_stage_if_any(scope, io::detach_gate_after_job_delete(&job_deleted)).await?;
    Ok(with_stage_retry(
        Action::requeue(ABORTED_RUN_REQUEUE),
        stage,
    ))
}
