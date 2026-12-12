//! The repository hold: a `Maintenance` whose repository is suspended or not
//! maintainable launches nothing, and only records the outcome of Jobs that
//! settled during the hold.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;
use crate::snapshot::job_terminal_state;
use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::Maintenance;
use kopiur_api::common::ScheduleDefaults;
use kube::{Api, ResourceExt};

use super::{
    due_mode, fold_completed_jobs, fold_job_outcome, maintenance_job_name, manual_job_name,
    manual_run_request, mover_mode, owned_or_logged, patch_condition_if_changed, patch_manual_run,
    record_handled_slot,
};
use kopiur_api::common::RunVerdict;

/// **Pure.** What holds a maintenance run behind its repository's
/// availability (G7, #413, #689): `None` = proceed; `Some((reason, message))`
/// = write `LeaseOwned=False` with that reason and wait. Exhaustive over
/// [`io::RepositoryAvailability`], so a suspended repository is never
/// maintained and never reported as merely unhealthy.
pub(super) fn maintenance_hold(
    availability: io::RepositoryAvailability,
    repo_ref: &kopiur_api::common::RepositoryRef,
    namespace: &str,
) -> Option<(&'static str, String)> {
    match availability {
        io::RepositoryAvailability::Available => None,
        io::RepositoryAvailability::NotReady => Some((
            crate::consts::WAITING_FOR_REPOSITORY_REASON,
            "waiting for the repository: it is not bootstrapped, unreachable, gone, or failed; \
             maintenance runs once it is healthy"
                .to_string(),
        )),
        io::RepositoryAvailability::Suspended => Some((
            crate::consts::REPOSITORY_SUSPENDED_REASON,
            io::repository_suspended_message(repo_ref, namespace),
        )),
    }
}

/// The G7/#689 repository hold: `true` when this pass must park (the caller
/// requeues), having written `LeaseOwned=False` with the hold's reason.
///
/// The hold stops NEW work only. A Job launched before it keeps running and
/// settles on its own; its outcome is recorded before parking
/// ([`observe_settled_runs`]), or a yielded slot (no `lastRunAt`) re-fires
/// after the unsuspend and a finished manual run reads as lost once its TTL
/// reaps it (#706 review).
pub(super) async fn held_behind_repository(
    ctx: &Context,
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    maint: &Maintenance,
    repo_defaults: Option<&ScheduleDefaults>,
    now: DateTime<Utc>,
) -> Result<bool> {
    let repo_ref = &maint.spec.repository;
    let namespace = maint
        .namespace()
        .ok_or_else(|| Error::Invariant("Maintenance has no namespace".into()))?;
    let name = maint.name_any();
    let availability = io::repository_maintainable_cached(ctx, repo_ref, &namespace).await?;
    let Some((reason, message)) = maintenance_hold(availability, repo_ref, &namespace) else {
        return Ok(false);
    };
    observe_settled_runs(api, job_api, &name, maint, repo_defaults, now).await?;
    patch_condition_if_changed(api, &name, maint, "False", reason, &message).await?;
    Ok(true)
}

/// Observe-only bookkeeping for a Maintenance HELD behind its repository
/// (suspended or not maintainable): record the outcome of any Job that was
/// launched before the hold and has since settled, and launch nothing.
///
/// - Every terminal mover Job not yet folded ⇒ its #871 outcome, exactly once
///   ([`fold_completed_jobs`], the same fold the unheld path runs; `Ready` is
///   left alone — the hold keeps precedence).
/// - The due cron slot's Job `Succeeded` ⇒ `status.<mode>.lastHandledAt`, the
///   same durable marker the unheld path writes ([`record_handled_slot`]). A
///   Job that yielded the lease advances no `lastRunAt`, so without this the
///   slot re-fires after the unsuspend once the Job's TTL has reaped it.
/// - The in-flight manual run's Job is terminal ⇒ answer `status.manualRun`
///   `Succeeded`/`Failed` and fold it into its mode's #871 outcome. Left
///   `Running`, a TTL reap during a long hold makes the resumed reconcile
///   report `ManualRunOutcomeLost` for a run that ran.
///
/// A FAILED cron Job is deliberately not acted on here: the unheld path's
/// response is a bounded re-spawn, which a hold must not do.
pub(super) async fn observe_settled_runs(
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    name: &str,
    maint: &Maintenance,
    repo_defaults: Option<&ScheduleDefaults>,
    now: DateTime<Utc>,
) -> Result<()> {
    fold_completed_jobs(api, job_api, name, maint).await?;
    if let Some((mode, slot)) = due_mode(maint, now, repo_defaults)
        && let Some(job) = job_api
            .get_opt(&maintenance_job_name(name, mode, slot))
            .await?
        && job_terminal_state(&job) == Some(true)
        && owned_or_logged(&job, maint)
    {
        record_handled_slot(api, name, maint, mode, slot, now).await?;
    }

    // A malformed request is surfaced by the unheld path; nothing to observe.
    let Ok(Some((requested, mode))) = manual_run_request(maint) else {
        return Ok(());
    };
    let Some(annotation_value) = maint
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(crate::consts::RUN_REQUESTED_ANNOTATION))
        .cloned()
    else {
        return Ok(());
    };
    let in_flight = maint
        .status
        .as_ref()
        .and_then(|st| st.manual_run.as_ref())
        .is_some_and(|m| {
            m.requested_at.as_deref() == Some(annotation_value.as_str())
                && m.mode == Some(mode)
                && m.phase.as_ref() == Some(&kopiur_api::ManualRunPhase::Running)
        });
    if !in_flight {
        return Ok(());
    }
    let Some(job) = job_api
        .get_opt(&manual_job_name(name, mode, requested))
        .await?
    else {
        return Ok(());
    };
    // A deleted namesake's Job with the same name answers nothing for us.
    if !owned_or_logged(&job, maint) {
        return Ok(());
    }
    let (phase, verdict) = match job_terminal_state(&job) {
        Some(true) => (kopiur_api::ManualRunPhase::Succeeded, RunVerdict::Succeeded),
        Some(false) => (kopiur_api::ManualRunPhase::Failed, RunVerdict::Failed),
        None => return Ok(()),
    };
    // #871: fold the run into its mode's outcome (exactly once, Job-stamped —
    // normally already done by `fold_completed_jobs` above, so a no-op); Ready
    // is left alone — the hold keeps precedence.
    fold_job_outcome(api, job_api, name, maint, mover_mode(mode), &job, verdict).await?;
    patch_manual_run(
        api,
        name,
        kopiur_api::ManualRunStatus {
            requested_at: Some(annotation_value),
            mode: Some(mode),
            phase: Some(phase),
            completed_at: Some(now.to_rfc3339()),
        },
    )
    .await
}
