//! Fold EVERY completed maintenance Job's run outcome (#871), independently of
//! which cron slot is due.
//!
//! The mover writes `status.<mode>.lastRunAt` while it is still running, and
//! [`super::due_mode`] searches for the next slot strictly after it. So by the
//! pass that sees a Job complete, the due slot is already the NEXT one and the
//! slot-keyed observation never looks at the finished Job: a success was never
//! folded (`LastRunSucceeded` stuck `Unknown`, or a recorded failure never
//! cleared). Each pass therefore lists this `Maintenance`'s mover Jobs and folds
//! every terminal one not yet stamped with
//! [`RUN_OUTCOME_RECORDED_ANNOTATION`](crate::consts::RUN_OUTCOME_RECORDED_ANNOTATION),
//! oldest completion first, through [`fold_job_outcome`] (cron and manual alike;
//! a yielded run is stamped but folds nothing). The slot-keyed paths keep only
//! their own jobs: the `lastHandledAt` re-fire guard, `status.manualRun`, the
//! failure condition, and the wedged-mover reap.
//!
//! A Job the TTL controller reaped before any pass folded it is simply absent
//! from the list: nothing is folded for it (as before), and the
//! `lastHandledAt` / `ManualRunOutcomeLost` paths still apply.

use crate::consts::{MAINTENANCE_SLOT_ANNOTATION, RUN_OUTCOME_RECORDED_ANNOTATION};
use crate::error::Result;
use crate::snapshot::{job_terminal_at, job_terminal_state};
use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::common::{PhaseLabel, RunVerdict};
use kopiur_api::maintenance::RunStatus;
use kopiur_api::{Maintenance, ManualRunMode};
use kopiur_kopia::MaintenanceMode;
use kube::Api;
use kube::api::{ListParams, Patch, PatchParams};

use super::{
    apply_run_outcome, fold_job_outcome, last_handled_at, maintenance_job_name,
    maintenance_job_selector, manual_job_name, mover_mode, refresh_ready_after_outcome,
    run_outcome_recorded, set_ready_if_changed,
};

/// Which kind of run a maintenance mover Job is. Exhaustive: a new run kind
/// must say how its Job is named before its outcome can be folded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunKind {
    /// A cron-scheduled slot of this mode.
    Cron(MaintenanceMode),
    /// An annotation-requested manual run of this mode.
    Manual(ManualRunMode),
}

impl RunKind {
    /// The maintenance mode the run's outcome folds into.
    pub(super) fn mode(self) -> MaintenanceMode {
        match self {
            RunKind::Cron(mode) => mode,
            RunKind::Manual(mode) => mover_mode(mode),
        }
    }

    /// The deterministic Job name this kind of run gets for `slot`.
    fn job_name(self, cr: &str, slot: DateTime<Utc>) -> String {
        match self {
            RunKind::Cron(mode) => maintenance_job_name(cr, mode, slot),
            RunKind::Manual(mode) => manual_job_name(cr, mode, slot),
        }
    }
}

/// **Pure.** Identify `job`'s run kind by re-deriving its deterministic name
/// from the slot annotation it was spawned with (robust to the truncated +
/// hashed long-name form). `None` for a Job this build did not name.
pub(super) fn job_run_kind(cr: &str, job: &Job) -> Option<RunKind> {
    let name = job.metadata.name.as_deref()?;
    let raw = job
        .metadata
        .annotations
        .as_ref()?
        .get(MAINTENANCE_SLOT_ANNOTATION)?;
    let slot = DateTime::parse_from_rfc3339(raw).ok()?.with_timezone(&Utc);
    [
        RunKind::Cron(MaintenanceMode::Quick),
        RunKind::Cron(MaintenanceMode::Full),
        RunKind::Manual(ManualRunMode::Quick),
        RunKind::Manual(ManualRunMode::Full),
    ]
    .into_iter()
    .find(|kind| kind.job_name(cr, slot) == name)
}

/// One terminal, not-yet-folded maintenance Job.
pub(super) struct PendingOutcome {
    pub(super) job: Job,
    pub(super) kind: RunKind,
    pub(super) verdict: RunVerdict,
    pub(super) finished_at: Option<DateTime<Utc>>,
}

/// **Pure.** The terminal Jobs in `jobs` whose outcome is not yet folded,
/// oldest completion first (an undated one sorts first, then by name, so the
/// order is total and stable). Running and already-stamped Jobs are skipped.
pub(super) fn pending_outcomes(cr: &str, jobs: &[Job]) -> Vec<PendingOutcome> {
    let mut pending: Vec<PendingOutcome> = jobs
        .iter()
        .filter(|job| !run_outcome_recorded(job))
        .filter_map(|job| {
            let verdict = if job_terminal_state(job)? {
                RunVerdict::Succeeded
            } else {
                RunVerdict::Failed
            };
            let Some(kind) = job_run_kind(cr, job) else {
                tracing::warn!(
                    maintenance = %cr,
                    job = job.metadata.name.as_deref().unwrap_or_default(),
                    "a finished maintenance Job has no recognizable slot annotation/name; \
                     its outcome cannot be attributed to quick or full and is not folded"
                );
                return None;
            };
            Some(PendingOutcome {
                job: job.clone(),
                kind,
                verdict,
                finished_at: job_terminal_at(job),
            })
        })
        .collect();
    pending.sort_by(|a, b| {
        (a.finished_at, a.job.metadata.name.as_deref())
            .cmp(&(b.finished_at, b.job.metadata.name.as_deref()))
    });
    pending
}

/// **Pure.** Whether `p` is a cron SUCCESS that a previous build already
/// folded through the `lastHandledAt` guard (which, before this module, carried
/// the cron-success outcome and stamped no Job): it finished no later than the
/// mode's recorded `lastHandledAt`. Re-folding it after a newer failure would
/// clear that failure, so it is stamped without folding.
pub(super) fn folded_by_handled_slot(maint: &Maintenance, p: &PendingOutcome) -> bool {
    let cron_success = match (p.kind, &p.verdict) {
        (RunKind::Cron(_), RunVerdict::Succeeded) => true,
        (RunKind::Cron(_), RunVerdict::Failed | RunVerdict::Unknown(_))
        | (RunKind::Manual(_), _) => false,
    };
    let handled = last_handled_at(maint, p.kind.mode());
    match (cron_success, p.finished_at, handled) {
        (true, Some(finished), Some(handled)) => finished <= handled,
        _ => false,
    }
}

/// Stamp `job` as recorded WITHOUT folding (see [`folded_by_handled_slot`]).
async fn stamp_only(job_api: &Api<Job>, job: &Job, verdict: &RunVerdict) -> Result<()> {
    let Some(job_name) = job.metadata.name.as_deref() else {
        return Ok(());
    };
    let body = Patch::Merge(serde_json::json!({
        "metadata": { "annotations": { RUN_OUTCOME_RECORDED_ANNOTATION: verdict.label() } }
    }));
    job_api
        .patch(job_name, &PatchParams::default(), &body)
        .await?;
    Ok(())
}

/// List this `Maintenance`'s mover Jobs and fold every terminal, unstamped one
/// (oldest completion first), threading the folded status forward so each
/// fold builds on the previous one. Returns the folded `(mode, block)` pairs in
/// fold order. Does NOT touch `Ready` — the held-behind-repository path calls
/// it too, and a hold keeps precedence ([`settle_completed_jobs`] refreshes it).
pub(super) async fn fold_completed_jobs(
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    name: &str,
    maint: &Maintenance,
) -> Result<Vec<(MaintenanceMode, RunStatus)>> {
    let jobs = job_api
        .list(&ListParams::default().labels(&maintenance_job_selector(name)))
        .await?;
    let mut current = maint.clone();
    let mut folded = Vec::new();
    for p in pending_outcomes(name, &jobs.items) {
        if folded_by_handled_slot(&current, &p) {
            stamp_only(job_api, &p.job, &p.verdict).await?;
            continue;
        }
        let mode = p.kind.mode();
        let next = fold_job_outcome(api, job_api, name, &current, mode, &p.job, p.verdict).await?;
        if let Some(next) = next {
            apply_run_outcome(
                current.status.get_or_insert_with(Default::default),
                mode,
                &next,
            );
            folded.push((mode, next));
        }
    }
    Ok(folded)
}

/// The unheld pass: [`fold_completed_jobs`], then derive `Ready` /
/// `LastRunSucceeded` ONCE — from the live status with every fold re-applied
/// when anything was folded, else from the observed status (transition-guarded,
/// G6, so a steady state writes nothing).
pub(super) async fn settle_completed_jobs(
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    name: &str,
    maint: &Maintenance,
) -> Result<()> {
    let folded = fold_completed_jobs(api, job_api, name, maint).await?;
    if folded.is_empty() {
        return set_ready_if_changed(api, name, maint).await;
    }
    refresh_ready_after_outcome(api, name, maint, |st| {
        for (mode, next) in &folded {
            apply_run_outcome(st, *mode, next);
        }
    })
    .await
}
