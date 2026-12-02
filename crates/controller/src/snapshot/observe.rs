//! Observing the run's mover Job once it exists: copy a terminal outcome into
//! `status` (the controller as source of truth for phase), or watch an
//! in-flight Job for a stuck staged PVC or a wedged pod.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::snapshot::SnapshotPhase;
use kopiur_api::{Origin, Snapshot};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

use super::{
    Pass, abort_job_and_reap_stage, cleanup_stage_if_any, fail_for_hook, finalize_succeeded,
    heal_slot_condition_in_flight, nudge_repository_reverify, patch_hook_failure, reconcile_pin,
    repository_shaped_failure, run_post_hooks_once, snapshot_ready_status, stage_cleanup,
    stamp_controller_failure, wedged_pod_message, with_stage_retry,
};

/// If the owned mover Job already reached a terminal state, copy phase/stats
/// into status (controller-as-source-of-truth for phase) and stop running; if
/// it is still in flight, watch it. `None` when the run has no Job yet — the
/// caller launches one.
pub(super) async fn observe_mover_job(pass: &Pass<'_>, origin: Origin) -> Result<Option<Action>> {
    let (ctx, namespace, name) = (pass.ctx, pass.namespace.as_str(), pass.name.as_str());
    let pinned_site = &pass.pinned_site;
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), pinned_site.namespace(namespace));
    let Some(job) = capture_job(&job_api, pinned_site, name, &pass.uid).await? else {
        return Ok(None);
    };
    let action = match job_terminal_state(&job) {
        Some(true) => job_succeeded(pass, origin).await?,
        Some(false) => job_failed(pass).await?,
        None => job_in_flight(pass, &job_api, &job).await?,
    };
    Ok(Some(action))
}

/// The mover Job completed.
async fn job_succeeded(pass: &Pass<'_>, origin: Origin) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let pinned_stage = pass.stage();
    // ADR §4.8: afterSnapshot hooks (resume/notify) complete — once —
    // before the terminal Succeeded patch. An aborting failure marks
    // the Snapshot Failed (the kopia snapshot exists, but the hook
    // contract was broken) unless the hook set continueOnFailure.
    if let Some((failure, policy_name)) =
        run_post_hooks_once(backup, ctx, api, namespace, name).await?
    {
        return fail_for_hook(
            ctx,
            backup,
            api,
            namespace,
            name,
            &failure,
            crate::hooks::HookPhase::After,
            &policy_name,
        )
        .await;
    }
    // Which terminal phase the mover already wrote decides what is
    // left to do. `Unchanged` is ALREADY final: kopia deliberately
    // wrote no manifest, so there is nothing to finalize and — the
    // load-bearing part — nothing to resolve. `finalize_succeeded`
    // ends in `resolve_succeeded_snapshot`, which takes the newest
    // manifest matching this identity; for a deduped run that is the
    // PREVIOUS Snapshot CR's manifest. Letting it run here would
    // stamp this CR with a kopia id it does not own, leaving two CRs
    // claiming one manifest and the first prune deleting it out from
    // under the second (#351).
    //
    // Note this was a bare `!= Some(Succeeded)`, which the compiler
    // cannot check — the new phase would have been silently
    // overwritten back to `Succeeded` on the very next reconcile.
    let mover_phase = backup.status.as_ref().and_then(|s| s.phase.as_ref());
    let unchanged = mover_phase == Some(&SnapshotPhase::Unchanged);
    let already_recorded = mover_already_recorded(mover_phase);
    if !already_recorded {
        finalize_succeeded(ctx, backup, api, name, namespace).await?;
    }
    // Reap the CSI staging objects (VolumeSnapshot + staged PVC) now the
    // mover is done — frees backend storage promptly (ownerRef GC is the
    // backstop). No-op for Direct (no staged objects recorded). The Job
    // is Complete, so the cleanup may wait for the volume to detach; a
    // `Retry` only shortens the requeue below, and the pin still runs.
    let stage = cleanup_stage_if_any(&pinned_stage, io::DetachGate::Enforce).await?;
    if unchanged {
        // Nothing to pin: `spec.pin` acts on a kopia manifest, and
        // this run produced none. Pinning would have to reach for
        // the previous CR's manifest — the same ownership confusion
        // as above, with the added twist that kopia REWRITES a
        // manifest id on pin, which would invalidate the owner's
        // recorded id.
        return Ok(with_stage_retry(Action::await_change(), stage));
    }
    // §13(c): reconcile kopia-side pin state with spec.pin once the
    // snapshot exists. A no-op when already in the desired state.
    reconcile_pin(backup, ctx, api, namespace, name, origin)
        .await
        .map(|action| with_stage_retry(action, stage))
}

/// Whether the phase the mover wrote is ALREADY a recorded success.
/// Exhaustive, not `matches!`: this decides whether to OVERWRITE the phase the
/// mover just wrote, so every phase must state whether it is already a
/// recorded success. Pure.
fn mover_already_recorded(mover_phase: Option<&SnapshotPhase>) -> bool {
    match mover_phase {
        Some(SnapshotPhase::Succeeded | SnapshotPhase::Unchanged) => true,
        Some(
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered,
        )
        | None => false,
        // UNREACHABLE in practice, and deliberately so: `run_decision`
        // at the top of this reconcile already answered `Wait` for an
        // unreadable phase and returned (with the warning + hold
        // requeue), so an `Unknown` Snapshot never gets this far.
        // `run_decision` is the real guard; this arm exists because
        // the match is exhaustive and must still state an answer.
        // `true` (= "leave it alone") is the answer consistent with
        // that guard — if the early return is ever removed, this
        // still refuses to overwrite a value the build cannot read.
        Some(SnapshotPhase::Unknown(_)) => true,
    }
}

/// The mover Job failed (it exhausted its retries).
async fn job_failed(pass: &Pass<'_>) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let pinned_stage = pass.stage();
    // Resume hooks run even when the backup FAILED — the canonical
    // pairing is quiesce/resume, and a database left locked because
    // the backup failed would turn one incident into two. A hook
    // failure here is surfaced on the condition but cannot mask the
    // primary mover failure.
    if let Some((failure, policy_name)) =
        run_post_hooks_once(backup, ctx, api, namespace, name).await?
    {
        patch_hook_failure(
            ctx,
            backup,
            api,
            name,
            &failure,
            crate::hooks::HookPhase::After,
            &policy_name,
            false,
        )
        .await?;
    }
    if backup.status.as_ref().and_then(|s| s.phase.as_ref()) != Some(&SnapshotPhase::Failed) {
        // Controller-stamped terminal failure (the mover didn't PATCH
        // Failed): stamped and counted once here.
        stamp_controller_failure(
            &pinned_stage,
            api,
            "MoverJobFailed",
            "the backup mover Job failed; see the Job/pod logs",
        )
        .await?;
        // A failed backup may mean the backend went away: nudge the repository
        // to re-probe now so the gate engages without waiting for the catalog
        // refresh. Best-effort — a nudge error must not mask the failure above.
        // Gated on the failure looking repository-shaped; the mover wrote no
        // `Failed` phase here but may still have PATCHed a failure block
        // before the Job gave up, and an absent block is fail-safe true.
        if repository_shaped_failure(backup.status.as_ref().and_then(|s| s.failure.as_ref())) {
            nudge_repository_reverify(ctx, backup, name, namespace).await;
        }
    }
    // The run is terminal (the Job exhausted its retries) — reap any CSI
    // staging objects. No-op for Direct.
    let stage = cleanup_stage_if_any(&pinned_stage, io::DetachGate::Enforce).await?;
    Ok(with_stage_retry(
        Action::requeue(stage_cleanup::ABORTED_RUN_REQUEUE),
        stage,
    ))
}

/// The Job exists but is still running/starting.
async fn job_in_flight(pass: &Pass<'_>, job_api: &Api<Job>, job: &Job) -> Result<Action> {
    let (_, backup, api, _, name) = pass.parts();
    if let Some(action) = staged_bind_watchdog(pass, job_api, job).await? {
        return Ok(action);
    }
    if let Some(action) = fail_wedged_pod(pass, job_api, job).await? {
        return Ok(action);
    }
    // Job exists but is still running/starting; mark Running and wait.
    if backup.status.as_ref().and_then(|s| s.phase.as_ref()) != Some(&SnapshotPhase::Running) {
        io::patch_status(
            api,
            name,
            snapshot_ready_status(
                backup,
                SnapshotPhase::Running,
                "MoverJobRunning",
                "the backup mover Job is in flight",
            ),
        )
        .await?;
    }
    // LAST status write of this arm, deliberately: clear a park left
    // standing by a Job-creation patch that failed after the Job was
    // already created. See `heal_slot_condition_in_flight`.
    heal_slot_condition_in_flight(api, backup, name).await;
    // #194 defense in depth: the Job exists, so a standing
    // `MoverPermitted` != True is stale. Live-based patch, after the
    // store-copy `snapshot_ready_status` write above; a no-op (no GET)
    // in the steady state.
    io::clear_stale_mover_permitted_in_flight(api, backup).await;
    Ok(Action::requeue(Duration::from_secs(30)))
}

/// Staged-PVC bind watchdog — run FIRST for an in-flight Job. `Some` ends the
/// pass: the staged PVC is still provisioning, or its pinned budget expired.
async fn staged_bind_watchdog(
    pass: &Pass<'_>,
    job_api: &Api<Job>,
    job: &Job,
) -> Result<Option<Action>> {
    let (ctx, backup, api, namespace, _) = pass.parts();
    let pinned_site = &pass.pinned_site;
    let pinned_stage = pass.stage();
    // Staged-PVC bind watchdog, FIRST: on a WaitForFirstConsumer class the
    // CSI restore/clone only starts when the mover pod schedules, so a slow
    // or hung bind leaves the pod Pending on a Pending claim. While the PVC
    // is provisioning the pod cannot be "wedged" — judging it so at the
    // 300 s pod-startup deadline and reaping the VolumeSnapshot mid-restore
    // was the forgejo/CephFS hourly hard-fail. Bound by the staging budget
    // PINNED at stamp time (the policy may be edited/deleted mid-run), it
    // fails with the same actionable reason as the pre-Job bind gate.
    match staged_pvc_watchdog(backup, ctx, pinned_site.namespace(namespace)).await? {
        StagedPvcWatch::Provisioning => Ok(Some(Action::requeue(Duration::from_secs(30)))),
        StagedPvcWatch::Expired { reason, message } => {
            let message = pinned_site.with_bind_hint(message);
            stamp_controller_failure(&pinned_stage, api, reason, &message).await?;
            // Stop the kubelet's retry loop, then reap the staged objects
            // (PVC before VS — the delete order that is safe mid-restore).
            // `Expired` implies `status.staged`, so the `has_stage` gate
            // inside is always open here.
            abort_job_and_reap_stage(&pinned_stage, job_api, job)
                .await
                .map(Some)
        }
        StagedPvcWatch::Clear => Ok(None),
    }
}

/// Fail fast on a wedged mover pod. `Some` ends the pass.
async fn fail_wedged_pod(pass: &Pass<'_>, job_api: &Api<Job>, job: &Job) -> Result<Option<Action>> {
    let (ctx, backup, api, namespace, _) = pass.parts();
    let pinned_site = &pass.pinned_site;
    let pinned_stage = pass.stage();
    // A wedged pod (impossible securityContext, missing image, Unschedulable)
    // never reaches a terminal phase, so `backoffLimit` never trips and only
    // the long `activeDeadlineSeconds` backstop would ever stop it — meanwhile
    // the kubelet retries every few seconds, hammering the API. Fail fast once
    // a pod has been wedged past the grace window, with an actionable reason.
    let grace =
        kopiur_api::common::pod_startup_deadline_seconds(backup.spec.failure_policy.as_ref());
    let verdict = io::wedged_pod_verdict(
        &ctx.client,
        pinned_site.namespace(namespace),
        &job.name_any(),
        grace,
    )
    .await?;
    let io::WedgedVerdict::Wedged { reason, message } = verdict else {
        return Ok(None);
    };
    stamp_controller_failure(
        &pinned_stage,
        api,
        "MoverPodWedged",
        &wedged_pod_message(&reason, &message, grace),
    )
    .await?;
    // Delete the wedged Job so the kubelet stops retrying immediately
    // — don't wait for TTL/ownerRef GC — then reap the stage.
    abort_job_and_reap_stage(&pinned_stage, job_api, job)
        .await
        .map(Some)
}

/// Find the capture Job using the same bounded name as creation. Prefer an
/// existing legacy Job for 58..=63-byte names so an upgrade never duplicates an
/// in-flight capture or reaps its staging/credentials while it is still active.
/// Longer raw names could not pass the API server's generated job-name labels.
///
/// A central Job has no legacy name and no owner reference, so it is looked up
/// by its pinned name and must carry this Snapshot's UID label: a Job of that
/// name belonging to another Snapshot is an error, never a Job to act on.
pub(super) async fn capture_job(
    jobs: &Api<Job>,
    site: &io::MoverSite,
    snapshot: &str,
    uid: &str,
) -> Result<Option<Job>> {
    match site {
        io::MoverSite::InNamespace => {
            let current = crate::naming::capped_job_name(snapshot);
            if let Some(legacy) = crate::naming::legacy_job_name(snapshot, &current)
                && let Some(job) = jobs.get_opt(&legacy).await?
            {
                return own_job(site, job, uid).map(Some);
            }
            jobs.get_opt(&current)
                .await?
                .map(|job| own_job(site, job, uid))
                .transpose()
        }
        io::MoverSite::Central(central) => jobs
            .get_opt(&central.job_name)
            .await?
            .map(|job| own_job(site, job, uid))
            .transpose(),
    }
}

/// `job` if it is this run's, else the name-conflict error. Central and
/// in-namespace Jobs share the operator namespace, so a Job found under this
/// run's name can be another Snapshot's: acting on it would report that
/// Snapshot's outcome as this one's, or let this run's watchdog delete it.
pub(super) fn own_job(site: &io::MoverSite, job: Job, uid: &str) -> Result<Job> {
    if site.is_foreign(&job.metadata, uid) {
        return Err(Error::MissingDependency(io::name_conflict_message(
            "Job",
            &job.namespace().unwrap_or_default(),
            &job.name_any(),
        )));
    }
    Ok(job)
}

/// Whether a Job reached a terminal state: `Some(true)` complete, `Some(false)`
/// failed, `None` still running. A thin wrapper over
/// [`io::mover_job_terminal`] (which also carries WHY the Job failed, #414) so
/// the two classifiers can never diverge.
pub(crate) fn job_terminal_state(job: &Job) -> Option<bool> {
    io::mover_job_terminal(job).map(|t| matches!(t, io::MoverJobTerminal::Complete))
}

/// What the running-Job staged-PVC bind watchdog observed.
pub(super) enum StagedPvcWatch {
    /// No staged source, or the staged PVC is Bound/absent — proceed to the
    /// normal wedged-pod check.
    Clear,
    /// The staged PVC is still Pending within the pinned staging budget — the
    /// mover pod cannot start yet and is NOT wedged; just requeue.
    Provisioning,
    /// The staged PVC is unbound past the pinned budget (or `Lost`) — terminal,
    /// with the same reason/message family as the pre-Job bind gate.
    Expired {
        reason: &'static str,
        message: String,
    },
}

/// IO half of the staged-PVC bind watchdog: read the staged PVC named in
/// `status.staged` and run it through the same pure [`io::pvc_bind_outcome`]
/// decision the pre-Job gate uses — the PVC's own `status.phase` is ground truth,
/// version-independent, where scheduler `Unschedulable`/`SchedulerError` message
/// text is not. The budget is `status.staged.stagingTimeoutSeconds` (pinned at
/// stamp time — never re-resolved from a policy that may have been edited or
/// deleted mid-run); a legacy stamp without the field gets the default budget
/// rather than an indefinite wait.
pub(super) async fn staged_pvc_watchdog(
    backup: &Snapshot,
    ctx: &Context,
    namespace: &str,
) -> Result<StagedPvcWatch> {
    let Some(staged) = backup.status.as_ref().and_then(|s| s.staged.as_ref()) else {
        return Ok(StagedPvcWatch::Clear);
    };
    let Some(pvc_name) = staged.pvc_name.as_deref() else {
        return Ok(StagedPvcWatch::Clear);
    };
    let pvc_api: Api<k8s_openapi::api::core::v1::PersistentVolumeClaim> =
        Api::namespaced(ctx.client.clone(), namespace);
    // A missing staged PVC is not this watchdog's problem (already reaped, or a
    // race with cleanup) — the wedge check / terminal paths handle the rest.
    let Some(pvc) = pvc_api.get_opt(pvc_name).await? else {
        return Ok(StagedPvcWatch::Clear);
    };
    let timeout = staged_watchdog_budget(staged.staging_timeout_seconds);
    Ok(
        match io::pvc_bind_outcome(
            &io::staged_pvc_observation(&pvc),
            namespace,
            pvc_name,
            staged.storage_class_name.as_deref(),
            timeout,
            chrono::Utc::now(),
        ) {
            io::PvcBindWait::Bound => StagedPvcWatch::Clear,
            io::PvcBindWait::Waiting(_) => StagedPvcWatch::Provisioning,
            io::PvcBindWait::Failed { reason, message } => {
                StagedPvcWatch::Expired { reason, message }
            }
        },
    )
}

/// The watchdog's bind budget from the pinned `status.staged.stagingTimeoutSeconds`:
/// `0` = the user's explicit "wait indefinitely"; absent (a stamp from before the
/// field existed) = the default staging budget, never an accidental infinite wait.
pub(super) fn staged_watchdog_budget(pinned_seconds: Option<i64>) -> Option<std::time::Duration> {
    match pinned_seconds {
        Some(0) => None,
        Some(s) if s > 0 => Some(std::time::Duration::from_secs(s as u64)),
        _ => Some(crate::consts::DEFAULT_STAGING_TIMEOUT),
    }
}
