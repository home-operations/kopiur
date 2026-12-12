//! Manual (annotation-requested) maintenance runs: parse the request, spawn its
//! Job, and project the outcome into `status.manualRun`.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;
use crate::naming::suffixed_job_name;
use crate::snapshot::job_terminal_state;
use crate::snapshot_schedule::SLOT_REQUEUE_RUNNING as REQUEUE_RUNNING;
use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::Maintenance;
use kopiur_kopia::MaintenanceMode;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use super::{
    apply_run_outcome, fold_job_outcome, has_active_maintenance_job, owned_by_maintenance,
    patch_condition_if_changed, refresh_ready_after_outcome, report_foreign_job,
    spawn_maintenance_job,
};
use kopiur_api::common::RunVerdict;

/// What the run-now annotations ask for, when there is an UNHANDLED request:
/// the pinned request timestamp + the run kind. Pure (ADR §5.2).
///
/// `None` when no annotation is present, or when `status.manualRun` already
/// answers this exact `requestedAt` (any phase — Running means a Job exists or
/// existed; the reconcile body resolves that separately). Unparseable values
/// are validation errors (the annotation is user input).
pub fn manual_run_request(
    maint: &Maintenance,
) -> Result<Option<(DateTime<Utc>, kopiur_api::ManualRunMode)>> {
    let annotations = maint.metadata.annotations.as_ref();
    let Some(raw) = annotations.and_then(|a| a.get(crate::consts::RUN_REQUESTED_ANNOTATION)) else {
        return Ok(None);
    };
    // Dedupe BEFORE parsing: a terminally-answered request stays answered even
    // if someone later scribbles garbage into the mode annotation.
    let answered = maint.status.as_ref().and_then(|st| st.manual_run.as_ref());
    let terminally_answered = |m: &kopiur_api::ManualRunStatus| {
        use kopiur_api::ManualRunPhase as P;
        // Exhaustive: this dedupe decides whether a user's run request is
        // DROPPED, so a new phase must state whether it counts as an answer.
        m.phase.as_ref().is_some_and(|p| match p {
            P::Succeeded | P::Failed => true,
            P::Running => false,
            // A phase this build cannot read is not an answer we can vouch for;
            // re-driving the request is idempotent (the Job name is keyed on
            // the request timestamp), whereas dropping it loses the run.
            P::Unknown(_) => false,
        })
    };
    if let Some(m) = answered
        && m.requested_at.as_deref() == Some(raw)
        && terminally_answered(m)
    {
        return Ok(None);
    }
    // Not deduped, and the recorded phase is one this build cannot read: the
    // request will be re-driven and `status.manualRun.phase` overwritten. Name
    // it first — the overwrite is the deliberate self-heal for a driving
    // reconciler (see `io::warn_unreadable_phase`), never a silent one.
    if let Some(p @ kopiur_api::ManualRunPhase::Unknown(_)) = answered
        .filter(|m| m.requested_at.as_deref() == Some(raw))
        .and_then(|m| m.phase.as_ref())
    {
        use kopiur_api::common::PhaseLabel;
        crate::io::warn_unreadable_phase(
            "Maintenance (manualRun)",
            maint.namespace().unwrap_or_default().as_str(),
            &maint.name_any(),
            p.label(),
        );
    }
    // Shared parse (also enforced at admission by the webhook) — one
    // validator, two callers.
    match kopiur_api::maintenance::parse_run_annotations(annotations) {
        Ok(request) => Ok(request),
        Err(msg) => Err(Error::Validation(msg)),
    }
}

/// Map the api-level manual mode onto the mover's maintenance mode. Exhaustive.
pub(super) fn mover_mode(mode: kopiur_api::ManualRunMode) -> MaintenanceMode {
    match mode {
        kopiur_api::ManualRunMode::Quick => MaintenanceMode::Quick,
        kopiur_api::ManualRunMode::Full => MaintenanceMode::Full,
    }
}

/// The `status.manualRun` for a run that reached a terminal `phase` now.
fn terminal_manual_run(
    requested_at: String,
    mode: kopiur_api::ManualRunMode,
    phase: kopiur_api::ManualRunPhase,
) -> kopiur_api::ManualRunStatus {
    kopiur_api::ManualRunStatus {
        requested_at: Some(requested_at),
        mode: Some(mode),
        phase: Some(phase),
        completed_at: Some(Utc::now().to_rfc3339()),
    }
}

/// Answer a manual run whose Job reached a terminal state: fold its #871
/// outcome into its mode FIRST (stamping the Job), THEN answer
/// `status.manualRun`, then refresh `Ready`/`LastRunSucceeded`.
///
/// The order is load-bearing: once `status.manualRun` answers the request,
/// [`manual_run_request`] dedupes it and no later reconcile revisits this
/// Job. Answering first meant a transient failure of the fold's status patch
/// lost the outcome forever (a failed run's streak never counted, a success
/// never cleared a prior failure). Folding first leaves the request
/// un-answered on failure, so it is retried; the Job stamp keeps that retry
/// exactly-once.
pub(super) async fn settle_manual_job(
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    name: &str,
    maint: &Maintenance,
    job: &Job,
    done: kopiur_api::ManualRunStatus,
) -> Result<()> {
    let (Some(mode), Some(phase)) = (done.mode, done.phase.as_ref()) else {
        return Err(Error::Invariant(
            "a terminal manualRun always carries its mode and phase".into(),
        ));
    };
    let verdict = match phase {
        kopiur_api::ManualRunPhase::Succeeded => RunVerdict::Succeeded,
        kopiur_api::ManualRunPhase::Failed => RunVerdict::Failed,
        kopiur_api::ManualRunPhase::Running | kopiur_api::ManualRunPhase::Unknown(_) => {
            return Err(Error::Invariant(
                "settle_manual_job called with a non-terminal manualRun phase".into(),
            ));
        }
    };
    let mode = mover_mode(mode);
    let folded = fold_job_outcome(api, job_api, name, maint, mode, job, verdict).await?;
    patch_manual_run(api, name, done.clone()).await?;
    refresh_ready_after_outcome(api, name, maint, |st| {
        if let Some(next) = &folded {
            apply_run_outcome(st, mode, next);
        }
        st.manual_run = Some(done);
    })
    .await
}

/// Patch `status.manualRun` from the TYPED struct (never hand-written field
/// names — the structural schema silently prunes typos).
pub(super) async fn patch_manual_run(
    api: &Api<Maintenance>,
    name: &str,
    manual: kopiur_api::ManualRunStatus,
) -> Result<()> {
    io::patch_status(
        api,
        name,
        serde_json::json!({ "manualRun": serde_json::to_value(&manual)? }),
    )
    .await
}

/// Drive an unhandled manual request: observe/spawn its Job, book-keep
/// `status.manualRun`. Returns `Some(action)` when the reconcile should stop
/// here (a manual Job is in flight), `None` to continue with the cron flow.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_manual_run(
    ctx: &Context,
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    namespace: &str,
    name: &str,
    maint: &Maintenance,
    repo: &io::ResolvedRepository,
    requested: DateTime<Utc>,
    mode: kopiur_api::ManualRunMode,
) -> Result<Option<Action>> {
    let requested_raw = requested.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    // The annotation value as the user wrote it (status pins it verbatim).
    let annotation_value = maint
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(crate::consts::RUN_REQUESTED_ANNOTATION))
        .cloned()
        .unwrap_or(requested_raw);
    let job_name = manual_job_name(name, mode, requested);
    let already_running = maint
        .status
        .as_ref()
        .and_then(|st| st.manual_run.as_ref())
        .is_some_and(|m| {
            m.requested_at.as_deref() == Some(annotation_value.as_str())
                && m.mode == Some(mode)
                && m.phase.as_ref() == Some(&kopiur_api::ManualRunPhase::Running)
        });
    match job_api.get_opt(&job_name).await? {
        Some(job) => {
            let run = ManualJobRun {
                ctx,
                api,
                job_api,
                namespace,
                name,
                maint,
            };
            observe_manual_job(&run, &job, &job_name, annotation_value, mode).await
        }
        None if already_running => {
            // The Job was TTL-reaped before its terminal state was observed:
            // be honest rather than silently re-running side-effectful work.
            let done =
                terminal_manual_run(annotation_value, mode, kopiur_api::ManualRunPhase::Failed);
            patch_manual_run(api, name, done.clone()).await?;
            // #871: the outcome is unknown, so the per-mode streak is left
            // alone; the Failed manualRun still fails `LastRunSucceeded` until a
            // later run of this mode succeeds (`maintenance_run_health`).
            refresh_ready_after_outcome(api, name, maint, |st| st.manual_run = Some(done)).await?;
            patch_condition_if_changed(
                api,
                name,
                maint,
                "False",
                "ManualRunOutcomeLost",
                "the manual maintenance Job was deleted before its result was read; \
                 re-annotate to run again",
            )
            .await?;
            Ok(None)
        }
        None => {
            // G3 single-flight: never two maintenance Jobs for one repository.
            if has_active_maintenance_job(job_api, name).await? {
                return Ok(Some(Action::requeue(REQUEUE_RUNNING)));
            }
            spawn_maintenance_job(
                ctx,
                namespace,
                name,
                &job_name,
                maint,
                repo,
                mover_mode(mode),
                requested,
            )
            .await?;
            patch_manual_run(
                api,
                name,
                kopiur_api::ManualRunStatus {
                    requested_at: Some(annotation_value),
                    mode: Some(mode),
                    phase: Some(kopiur_api::ManualRunPhase::Running),
                    completed_at: None,
                },
            )
            .await?;
            tracing::info!(maint = %name, ?mode, requested = %requested.to_rfc3339(), "spawned manual maintenance Job");
            Ok(Some(Action::requeue(REQUEUE_RUNNING)))
        }
    }
}

/// Everything the manual-run Job-observation arm needs from the reconcile pass.
pub(super) struct ManualJobRun<'a> {
    pub(super) ctx: &'a Context,
    pub(super) api: &'a Api<Maintenance>,
    pub(super) job_api: &'a Api<Job>,
    pub(super) namespace: &'a str,
    pub(super) name: &'a str,
    pub(super) maint: &'a Maintenance,
}

/// The manual request's Job exists: answer it from its terminal state, keep
/// waiting while it runs — or, when this Maintenance does not own it (a
/// deleted namesake's Job under the same name), surface the block and wait
/// without answering the request from it.
pub(super) async fn observe_manual_job(
    run: &ManualJobRun<'_>,
    job: &Job,
    job_name: &str,
    annotation_value: String,
    mode: kopiur_api::ManualRunMode,
) -> Result<Option<Action>> {
    let ManualJobRun {
        ctx,
        api,
        job_api,
        namespace,
        name,
        maint,
    } = *run;
    if !owned_by_maintenance(job, maint) {
        report_foreign_job(ctx, api, maint, job_name, "manual run request").await?;
        return Ok(Some(Action::requeue(REQUEUE_RUNNING)));
    }
    match job_terminal_state(job) {
        Some(true) => {
            let done = terminal_manual_run(
                annotation_value,
                mode,
                kopiur_api::ManualRunPhase::Succeeded,
            );
            settle_manual_job(api, job_api, name, maint, job, done).await?;
            Ok(None)
        }
        Some(false) => {
            let done =
                terminal_manual_run(annotation_value, mode, kopiur_api::ManualRunPhase::Failed);
            settle_manual_job(api, job_api, name, maint, job, done).await?;
            patch_condition_if_changed(
                api,
                name,
                maint,
                "False",
                "MaintenanceFailed",
                "manual maintenance Job failed; see the Job/pod logs",
            )
            .await?;
            io::nudge_repository_reverify(ctx, &maint.spec.repository, namespace, name).await;
            Ok(None)
        }
        None => Ok(Some(Action::requeue(REQUEUE_RUNNING))),
    }
}

/// Deterministic name for a MANUAL run's Job: same shape as the cron slots but
/// with distinct `mq`/`mf` tokens, so a manual run at second X can never
/// collide with a cron slot at second X.
pub(super) fn manual_job_name(
    cr: &str,
    mode: kopiur_api::ManualRunMode,
    requested: DateTime<Utc>,
) -> String {
    let m = match mode {
        kopiur_api::ManualRunMode::Quick => "mq",
        kopiur_api::ManualRunMode::Full => "mf",
    };
    suffixed_job_name(cr, &format!("-{m}-{}", requested.timestamp()))
}
