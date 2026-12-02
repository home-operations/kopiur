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

use super::{backup_policy, capture_job, job_terminal_state, snapshot_ready_status};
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

/// How soon to look again while the staged-source cleanup is waiting: for the
/// staged volume to detach ([`io::claim_detach_gate`]), or for a central run's
/// deleted `VolumeSnapshot` to be released by the CSI provisioner's finalizer
/// ([`io::release_source_protection`]). Both waits are bounded where they are
/// decided, so this cadence cannot turn into a standing poll.
pub(super) const STAGE_CLEANUP_RETRY: Duration = Duration::from_secs(5);

/// The `action` an arm was about to return, or a prompt requeue when the
/// staged-source cleanup has to come back ([`io::StageCleanup::Retry`]). The
/// Snapshot is terminal by then, so the next pass re-enters the cleanup through
/// its terminal arm. Pure.
pub(super) fn with_stage_retry(action: Action, stage: io::StageCleanup) -> Action {
    match stage {
        io::StageCleanup::Complete => action,
        io::StageCleanup::Retry => Action::requeue(STAGE_CLEANUP_RETRY),
    }
}

/// What the deletion of a staged Snapshot does about its in-namespace mover Job
/// before the staged objects are reaped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StagedJobStep {
    /// No Job, or a finished one: nothing starts another pod.
    Settled,
    /// A live Job of this Snapshot: delete it.
    Delete,
    /// A live Job that this Snapshot does not own: leave it alone.
    Leave,
}

/// Decide [`StagedJobStep`] for the Job found under this Snapshot's name. Pure.
pub(super) fn staged_job_step(job: Option<&Job>, snapshot_uid: &str) -> StagedJobStep {
    let Some(job) = job else {
        return StagedJobStep::Settled;
    };
    match job_terminal_state(job) {
        Some(true | false) => StagedJobStep::Settled,
        None => {
            if job.owner_references().iter().any(|o| o.uid == snapshot_uid) {
                StagedJobStep::Delete
            } else {
                StagedJobStep::Leave
            }
        }
    }
}

/// Make sure no mover Job of a Snapshot that is being deleted can start another
/// pod, and say whether the staged-source cleanup may wait for the volume to
/// detach. A central Job was already deleted by [`delete_central_jobs`]. Any
/// doubt (an unreadable or undeletable Job) answers [`io::DetachGate::Skip`],
/// which is the cleanup as it was before the wait existed.
pub(super) async fn settle_job_before_stage_cleanup(
    ctx: &Context,
    site: &io::MoverSite,
    namespace: &str,
    name: &str,
    uid: &str,
) -> io::DetachGate {
    match site {
        io::MoverSite::Central(_) => io::DetachGate::Enforce,
        io::MoverSite::InNamespace => {
            let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
            let Ok(job) = capture_job(&job_api, site, name, uid).await else {
                return io::DetachGate::Skip;
            };
            match (staged_job_step(job.as_ref(), uid), job) {
                (StagedJobStep::Settled, _) => io::DetachGate::Enforce,
                (StagedJobStep::Delete, Some(job)) => io::detach_gate_after_job_delete(
                    &job_api
                        .delete(&job.name_any(), &io::delete_exactly(&job.metadata))
                        .await,
                ),
                (StagedJobStep::Delete, None) | (StagedJobStep::Leave, _) => io::DetachGate::Skip,
            }
        }
    }
}

/// Whether this run may have staged objects to reap (see
/// [`io::MoverSite::may_have_stage`]).
pub(super) fn has_stage(backup: &Snapshot, site: &io::MoverSite) -> bool {
    site.may_have_stage(
        backup
            .status
            .as_ref()
            .and_then(|s| s.staged.as_ref())
            .is_some(),
    )
}

/// Whether the staged-source teardown may proceed for a `Succeeded` Snapshot.
///
/// The mover stamps `phase: Succeeded` on the CR itself *before* its pod has
/// exited and *before* the Job controller marks the Job terminal. Reaping the
/// staged `-src` PVC + mover pod while the Job is still Active makes the Job
/// controller treat the vanished pod as a failure and spawn a replacement pod
/// that can never schedule (the `-src` PVC is already gone) — the Job then
/// lingers `Active` forever and trips `KubeJobNotCompleted` (#103). Only reap
/// once the Job is terminal (Complete/Failed) or already gone (TTL-reaped, or a
/// discovered Snapshot that never owned a Job).
pub(super) fn staged_teardown_ready(job: Option<&Job>) -> bool {
    match job {
        None => true,
        Some(j) => job_terminal_state(j).is_some(),
    }
}
