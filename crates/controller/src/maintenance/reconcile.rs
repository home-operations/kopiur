//! The `Maintenance` reconcile entry point and its top-level dispatch: tenancy and
//! hold gates, manual runs, then the cron-scheduled quick/full pass.

use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io;
use crate::snapshot::job_terminal_state;
use crate::snapshot_schedule::SLOT_REQUEUE_RUNNING as REQUEUE_RUNNING;
use chrono::Utc;
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::common::RunVerdict;
use kopiur_api::{Maintenance, StorageOnlyConsumer, validate};
use kube::api::DeleteParams;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};
use std::time::Duration;

use super::{
    cap, due_mode, ensure_maintenance_tenancy, handle_manual_run, has_active_maintenance_job,
    held_behind_repository, maintenance_job_name, manual_run_request, next_wakeup,
    owned_by_maintenance, patch_condition_if_changed, record_handled_slot, record_job_outcome,
    report_foreign_job, report_server_repository, settle_completed_jobs, spawn_maintenance_job,
};

/// Requeue while waiting for the repository to become `Ready` (G7).
const REQUEUE_NOT_READY: Duration = Duration::from_secs(60);

/// Requeue after a failed maintenance Job: re-check (and, once the failed Job is
/// TTL-reaped, re-spawn as a bounded retry).
const REQUEUE_FAILED: Duration = Duration::from_secs(300);

/// Reconcile a `Maintenance`.
#[tracing::instrument(skip(maint, ctx), fields(kind = "Maintenance", namespace = %maint.namespace().unwrap_or_default(), name = %maint.name_any()))]
pub async fn reconcile(
    maint: std::sync::Arc<Maintenance>,
    ctx: std::sync::Arc<Context>,
) -> Result<Action> {
    let start = std::time::Instant::now();
    // #887: a child the apiserver rejected is surfaced as a non-terminal
    // `Stalled=True`, and cleared once a pass applies it.
    let result = crate::io::surface_child_rejection_in_namespace(
        &ctx.client,
        maint.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&maint, &ctx)),
    )
    .await;
    ctx.metrics
        .record_reconcile("Maintenance", start.elapsed().as_secs_f64());
    record_maintenance_status_metrics(&maint, &ctx, result.is_ok()).await;
    result
}

/// Mirror the last full-maintenance reclaimed-bytes gauge from the freshest
/// status on success (Maintenance has no phase gauge to clear). See the Snapshot
/// equivalent for why the status is re-read rather than taken from the cache copy.
async fn record_maintenance_status_metrics(maint: &Maintenance, ctx: &Context, ok: bool) {
    let (Some(ns), name) = (maint.namespace(), maint.name_any()) else {
        return;
    };
    if !ok {
        return;
    }
    let api: Api<Maintenance> = Api::namespaced(ctx.client.clone(), &ns);
    if let Ok(Some(latest)) = api.get_opt(&name).await
        && let Some(bytes) = latest
            .status
            .as_ref()
            .and_then(|s| s.full.as_ref())
            .and_then(|f| f.last_content_reclaimed_bytes)
    {
        ctx.metrics.set_maintenance_reclaimed_bytes(&latest, bytes);
    }
}

async fn reconcile_inner(maint: &Maintenance, ctx: &Context) -> Result<Action> {
    let errs = validate::validate_maintenance(&maint.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let namespace = maint
        .namespace()
        .ok_or_else(|| Error::Invariant("Maintenance has no namespace".into()))?;
    let name = maint.name_any();
    let api: Api<Maintenance> = Api::namespaced(ctx.client.clone(), &namespace);

    let repo_ref = &maint.spec.repository;
    // Tenancy (#677) — see `ensure_maintenance_tenancy`.
    ensure_maintenance_tenancy(maint, repo_ref, ctx, &namespace).await?;
    // Launch-side (Job spawn inputs) — store-backed point read (#382 M2).
    let consumer = StorageOnlyConsumer::Maintenance;
    let repo =
        match io::resolve_storage_repository_cached(ctx, consumer, repo_ref, &namespace).await {
            Ok(repo) => repo,
            Err(e) => {
                if let Error::ServerRepositoryRefused(why) = &e {
                    report_server_repository(&api, &name, maint, &why.to_string()).await?;
                }
                return Err(e);
            }
        };
    // GitHub #174 item 3: the last of the cascade levels for BOTH scheduling
    // inputs — timezone (per-cron → schedule-level → repo
    // `scheduleDefaults.timezone` → UTC) and jitter (per-cron → repo
    // `scheduleDefaults.jitter` → none) — resolved in `slot_for`.
    let repo_defaults = repo.schedule_defaults.as_ref();

    // G7: wait unless maintenance can plausibly help (issue #413). The gate is
    // keyed on bootstrapped-before + degradation cause
    // (`health::maintenance_may_proceed`), NOT strictly `phase == Ready`: an
    // already-bootstrapped repository that went `Degraded` because its index
    // blobs need compacting must still receive maintenance — maintenance IS
    // the cure, and withholding it deadlocks the repository. Deferral is
    // reserved for a never-bootstrapped repo (a maintenance pod would be
    // doomed), a CONFIRMED-unreachable/vanished backend (the #345 breaker
    // semantics), and terminal/unknown phases.
    //
    // #689: a SUSPENDED repository holds maintenance too — including the owned
    // `Maintenance` CR the repository projected before it was suspended, and
    // an externally-authored one, neither of which the repository's own
    // suspend branch can reach.
    let now = Utc::now();
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), &namespace);

    if held_behind_repository(ctx, &api, &job_api, maint, repo_defaults, now).await? {
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    // The repository accepts maintenance and we got this far: fold the outcome
    // of EVERY completed mover Job not yet folded (#871 — independent of which
    // cron slot is due: the mover bumps `lastRunAt` before its Job completes,
    // so the due slot has usually moved on by the time the Job finishes), then
    // mark Maintenance Ready (ADR-0005 §2) once from the result so
    // `kubectl wait --for=condition=Ready` works and `LastRunSucceeded` (and,
    // under `readiness.mode: RunOutcome`, the `Ready` gate) never lags an
    // outcome. Transition-guarded so it does not hot-loop on its own status.
    // The mover still owns the `LeaseOwned` condition; `set_ready` upserts
    // Ready/Reconciling/Stalled without clobbering it.
    settle_completed_jobs(&api, &job_api, &name, maint).await?;

    // An annotation-requested manual run takes precedence over waiting for the
    // next cron slot — but flows through the SAME spawn path (mover, lease,
    // single-flight), so it can't bypass any guarantee the cron path has.
    // A MALFORMED annotation must not suspend scheduled maintenance: surface
    // it as a condition and fall through to the cron flow (degrade-not-crash).
    match manual_run_request(maint) {
        Ok(Some((requested, manual_mode))) => {
            if let Some(action) = handle_manual_run(
                ctx,
                &api,
                &job_api,
                &namespace,
                &name,
                maint,
                &repo,
                requested,
                manual_mode,
            )
            .await?
            {
                return Ok(action);
            }
        }
        Ok(None) => {}
        Err(Error::Validation(msg)) => {
            patch_condition_if_changed(&api, &name, maint, "False", "InvalidRunRequest", &msg)
                .await?;
        }
        Err(e) => return Err(e),
    }

    // Nothing due → sleep until the earliest next slot (capped).
    let Some((mode, slot)) = due_mode(maint, now, repo_defaults) else {
        return Ok(Action::requeue(cap(next_wakeup(
            maint,
            now,
            None,
            repo_defaults,
        ))));
    };

    let job_name = maintenance_job_name(&name, mode, slot);
    match job_api.get_opt(&job_name).await? {
        Some(job) => {
            let cron = CronRun {
                ctx,
                api: &api,
                job_api: &job_api,
                namespace: &namespace,
                name: &name,
                maint,
            };
            observe_cron_job(&cron, mode, slot, &job, &job_name, now, repo_defaults).await
        }
        None => {
            // G3: never run two maintenance Jobs for one repository at once.
            if has_active_maintenance_job(&job_api, &name).await? {
                return Ok(Action::requeue(REQUEUE_RUNNING));
            }
            spawn_maintenance_job(ctx, &namespace, &name, &job_name, maint, &repo, mode, slot)
                .await?;
            tracing::info!(maint = %name, ?mode, slot = %slot.to_rfc3339(), "spawned maintenance Job");
            Ok(Action::requeue(REQUEUE_RUNNING))
        }
    }
}

/// Everything the cron Job-observation arm needs from the reconcile pass.
pub(super) struct CronRun<'a> {
    pub(super) ctx: &'a Context,
    pub(super) api: &'a Api<Maintenance>,
    pub(super) job_api: &'a Api<Job>,
    pub(super) namespace: &'a str,
    pub(super) name: &'a str,
    pub(super) maint: &'a Maintenance,
}

/// The due cron slot's Job exists: settle its terminal state (the re-fire
/// guard, the failure condition — its #871 outcome is folded from the Job by
/// `settle_completed_jobs`) or watch it for a wedged start.
pub(super) async fn observe_cron_job(
    run: &CronRun<'_>,
    mode: kopiur_kopia::MaintenanceMode,
    slot: chrono::DateTime<Utc>,
    job: &Job,
    job_name: &str,
    now: chrono::DateTime<Utc>,
    repo_defaults: Option<&kopiur_api::common::ScheduleDefaults>,
) -> Result<Action> {
    let CronRun {
        ctx,
        api,
        job_api,
        namespace,
        name,
        maint,
    } = *run;
    // A Job under this slot's name that this Maintenance does not own (a
    // deleted namesake's): it neither marks the slot handled, nor fails it,
    // nor may be reaped or overwritten — surface the block and wait.
    if !owned_by_maintenance(job, maint) {
        report_foreign_job(ctx, api, maint, job_name, "cron slot").await?;
        return Ok(Action::requeue(REQUEUE_RUNNING));
    }
    match job_terminal_state(job) {
        // Succeeded: the slot was handled (the mover ran maintenance, or
        // yielded the lease and recorded a condition). Record that DURABLY in
        // `status.<mode>.lastHandledAt` — the Job self-reaps via its TTL,
        // and a yield does not advance `lastRunAt`, so without the durable
        // marker the same slot re-fired after every TTL reap (a yield Job per
        // hour, forever). The #871 outcome was already folded from the Job
        // itself this pass (`settle_completed_jobs`). Then sleep until the
        // next slot.
        Some(true) => {
            record_handled_slot(api, name, maint, mode, slot, now).await?;
            Ok(Action::requeue(cap(next_wakeup(
                maint,
                now,
                Some((mode, slot)),
                repo_defaults,
            ))))
        }
        // Failed: surface the condition once (transition-guarded) and re-check.
        // The failed Job lingers until its TTL (pod logs stay reachable), then
        // a fresh reconcile re-spawns this slot as a bounded retry.
        Some(false) => {
            // #871: the failure outcome was already folded (exactly once,
            // Job-stamped) by `settle_completed_jobs` earlier this pass.
            patch_condition_if_changed(
                api,
                name,
                maint,
                "False",
                "MaintenanceFailed",
                "maintenance Job failed; see the Job/pod logs",
            )
            .await?;
            io::nudge_repository_reverify(ctx, &maint.spec.repository, namespace, name).await;
            Ok(Action::requeue(REQUEUE_FAILED))
        }
        // Still running — but a mover that can't START (impossible securityContext, bad
        // image, unschedulable) never terminates, so it would otherwise hang to the 48h
        // backstop. Past the startup deadline, surface it and reap the wedged Job; the
        // failed-slot backoff (REQUEUE_FAILED) then re-spawns it as a bounded retry,
        // exactly like a normally-failed slot.
        None => {
            let grace = kopiur_api::common::pod_startup_deadline_seconds(
                maint.spec.failure_policy.as_ref(),
            );
            if let io::WedgedVerdict::Wedged { reason, message } =
                io::wedged_pod_verdict(&ctx.client, namespace, job_name, grace).await?
            {
                // A mover that never started is a failed run of this mode.
                record_job_outcome(
                    api,
                    job_api,
                    name,
                    maint,
                    mode,
                    job,
                    RunVerdict::Failed,
                    None,
                )
                .await?;
                patch_condition_if_changed(
                    api,
                    name,
                    maint,
                    "False",
                    "MoverPodWedged",
                    &crate::snapshot::wedged_pod_message(&reason, &message, grace),
                )
                .await?;
                // Reap the wedged Job (cascade) so the kubelet stops
                // retrying. BEST-EFFORT: an error must not turn the
                // surfaced condition into a reconcile error.
                let _ = job_api.delete(job_name, &DeleteParams::background()).await;
                return Ok(Action::requeue(REQUEUE_FAILED));
            }
            Ok(Action::requeue(REQUEUE_RUNNING))
        }
    }
}

/// `error_policy` for the `Maintenance` controller.
pub fn error_policy(
    obj: std::sync::Arc<Maintenance>,
    err: &Error,
    ctx: std::sync::Arc<Context>,
) -> Action {
    error_policy_for("Maintenance", obj.as_ref(), err, &ctx)
}
