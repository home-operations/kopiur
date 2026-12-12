//! Run outcomes (#871): fold each maintenance Job's terminal state into the
//! per-mode `status.{quick,full}.{lastOutcome,consecutiveFailures}` exactly
//! once, and reduce the whole status to the shared [`RunHealth`] that drives
//! `LastRunSucceeded` and the opt-in `readiness.mode: RunOutcome` fold.
//!
//! **Exactly once.** A terminal Job is observed zero-to-many times (every
//! requeue until its TTL reaps it), so the streak cannot be bumped on
//! observation alone. Two markers make the fold idempotent:
//!
//! - a cron **success** rides the existing `lastHandledAt` guard
//!   (`record_handled_slot`): the outcome is written in the SAME merge patch as
//!   the handled-slot stamp, so it is folded exactly when the slot is.
//! - every other outcome (a cron failure, a wedged-and-reaped mover, a manual
//!   run either way) stamps [`RUN_OUTCOME_RECORDED_ANNOTATION`] on the Job
//!   itself. It self-cleans with the Job's TTL and survives an operator
//!   restart. A bounded retry of a failed slot is a NEW Job (the old one was
//!   reaped), so each failed attempt counts once — they are real runs.
//!
//! The status is written BEFORE the Job is stamped: a crash in between
//! re-counts one failure rather than silently losing it. Over-reporting a
//! failure streak by one is recoverable (the next success resets it); a lost
//! failure is the silent-data-loss shape this operator exists to avoid.

use crate::consts::RUN_OUTCOME_RECORDED_ANNOTATION;
use crate::error::{Error, Result};
use crate::io;
use crate::run_outcome::RunHealth;
use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::common::{PhaseLabel, RunVerdict};
use kopiur_api::maintenance::RunStatus;
use kopiur_api::{Maintenance, MaintenanceStatus, ManualRunPhase, ManualRunStatus};
use kopiur_kopia::MaintenanceMode;
use kube::Api;
use kube::api::{Patch, PatchParams};

use super::{mover_mode, record_handled_slot, refresh_ready_after_outcome, run_yielded};

/// The status key for `mode`'s per-kind run block.
pub(super) fn mode_key(mode: MaintenanceMode) -> &'static str {
    match mode {
        MaintenanceMode::Quick => "quick",
        MaintenanceMode::Full => "full",
    }
}

/// `mode`'s per-kind run block, if any.
pub(super) fn run_status(
    status: Option<&MaintenanceStatus>,
    mode: MaintenanceMode,
) -> Option<&RunStatus> {
    let status = status?;
    match mode {
        MaintenanceMode::Quick => status.quick.as_ref(),
        MaintenanceMode::Full => status.full.as_ref(),
    }
}

/// **Pure.** `prev` with one more completed run folded in: a failure extends
/// the streak, a success resets it to `0`; `lastOutcome` is always set. Every
/// other (mover-owned) field is carried over untouched.
pub(super) fn record_run_outcome(prev: Option<&RunStatus>, verdict: RunVerdict) -> RunStatus {
    let mut next = prev.cloned().unwrap_or_default();
    let streak = next.consecutive_failures.unwrap_or(0).max(0);
    next.consecutive_failures = match &verdict {
        RunVerdict::Failed => Some(streak.saturating_add(1)),
        RunVerdict::Succeeded => Some(0),
        // Never produced by this build; recorded verbatim without touching a
        // streak it cannot interpret.
        RunVerdict::Unknown(_) => next.consecutive_failures,
    };
    next.last_outcome = Some(verdict);
    next
}

/// **Pure.** The healed quick block when folding `verdict` for `mode` makes
/// a recorded QUICK failure obsolete: a FULL run does everything a quick run
/// does (full ⊇ quick), so a full SUCCESS folded after a quick failure heals
/// the quick track too (`lastOutcome: Succeeded`, streak reset). `None` when
/// nothing heals — not a full success, or quick's latest run did not fail.
/// Folding is in observation order, so a quick failure folded AFTER the full
/// success still stands. Exhaustive over the mode and the verdict.
pub(super) fn healed_quick(
    status: Option<&MaintenanceStatus>,
    mode: MaintenanceMode,
    verdict: &RunVerdict,
) -> Option<RunStatus> {
    let full_succeeded = match (mode, verdict) {
        (MaintenanceMode::Full, RunVerdict::Succeeded) => true,
        (MaintenanceMode::Full, RunVerdict::Failed | RunVerdict::Unknown(_))
        | (MaintenanceMode::Quick, _) => false,
    };
    let quick = run_status(status, MaintenanceMode::Quick)?;
    let quick_failed = match quick.last_outcome.as_ref()? {
        RunVerdict::Failed => true,
        RunVerdict::Succeeded | RunVerdict::Unknown(_) => false,
    };
    (full_succeeded && quick_failed).then(|| record_run_outcome(Some(quick), RunVerdict::Succeeded))
}

/// [`run_outcome_patch`] for `mode`'s `next` block, plus the
/// [`healed_quick`] block when the fold heals it — one merge patch.
pub(super) fn run_outcome_patch_healing(
    status: Option<&MaintenanceStatus>,
    mode: MaintenanceMode,
    next: &RunStatus,
) -> serde_json::Value {
    let mut body = run_outcome_patch(mode, next);
    if let Some(verdict) = next.last_outcome.as_ref()
        && let Some(quick) = healed_quick(status, mode, verdict)
        && let (Some(obj), serde_json::Value::Object(q)) = (
            body.as_object_mut(),
            run_outcome_patch(MaintenanceMode::Quick, &quick),
        )
    {
        obj.extend(q);
    }
    body
}

/// **Pure.** The merge-patch body writing ONLY `mode`'s outcome fields. The
/// mover owns `lastRunAt`/stats on the same block; a whole-block write from
/// the reconcile-start snapshot could roll those back.
pub(super) fn run_outcome_patch(mode: MaintenanceMode, run: &RunStatus) -> serde_json::Value {
    serde_json::json!({
        mode_key(mode): {
            "lastOutcome": run.last_outcome.as_ref().map(|v| v.label().to_string()),
            "consecutiveFailures": run.consecutive_failures,
        }
    })
}

/// Copy `run`'s outcome fields onto `mode`'s block of `status` (in memory), the
/// local mirror of [`run_outcome_patch_healing`] (so it heals quick too).
pub(super) fn apply_run_outcome(
    status: &mut MaintenanceStatus,
    mode: MaintenanceMode,
    run: &RunStatus,
) {
    if let Some(verdict) = run.last_outcome.as_ref()
        && let Some(quick) = healed_quick(Some(status), mode, verdict)
        && let Some(block) = status.quick.as_mut()
    {
        block.last_outcome = quick.last_outcome;
        block.consecutive_failures = quick.consecutive_failures;
    }
    let slot = match mode {
        MaintenanceMode::Quick => &mut status.quick,
        MaintenanceMode::Full => &mut status.full,
    };
    let block = slot.get_or_insert_with(RunStatus::default);
    block.last_outcome = run.last_outcome.clone();
    block.consecutive_failures = run.consecutive_failures;
}

/// Whether this Job's outcome was already folded into the status.
pub(super) fn run_outcome_recorded(job: &Job) -> bool {
    job.metadata
        .annotations
        .as_ref()
        .is_some_and(|a| a.contains_key(RUN_OUTCOME_RECORDED_ANNOTATION))
}

/// Fold one terminal Job's `verdict` into `mode`'s run block exactly once (see
/// the module docs) and stamp the Job. Returns the folded block, or `None` when
/// this Job was already folded or its run YIELDED the lease (read from the
/// live `LeaseOwned` condition). Does NOT touch `Ready`: the held-behind-repository
/// path records outcomes too, and a structural hold keeps precedence over the
/// readiness fold — the unheld path uses [`record_job_outcome`].
pub(super) async fn fold_job_outcome(
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    name: &str,
    maint: &Maintenance,
    mode: MaintenanceMode,
    job: &Job,
    verdict: RunVerdict,
) -> Result<Option<RunStatus>> {
    if run_outcome_recorded(job) {
        return Ok(None);
    }
    // A run that YIELDED the lease exits successfully but did no GC/compaction:
    // not a success, so it folds nothing (the Job is still stamped, once).
    let yielded = match &verdict {
        RunVerdict::Succeeded => run_yielded(api, name, maint).await,
        RunVerdict::Failed | RunVerdict::Unknown(_) => false,
    };
    let (next, stamp) = if yielded {
        (None, YIELDED_STAMP)
    } else {
        let next = record_run_outcome(run_status(maint.status.as_ref(), mode), verdict.clone());
        let body = run_outcome_patch_healing(maint.status.as_ref(), mode, &next);
        io::patch_status(api, name, body).await?;
        (Some(next), verdict.label())
    };
    // A Job read back from the apiserver always has a name; without one the
    // exactly-once stamp cannot be written and the outcome would be re-folded
    // on every pass — fail loudly instead of skipping silently.
    let Some(job_name) = job.metadata.name.as_deref() else {
        return Err(Error::Invariant(format!(
            "Maintenance {name}: a terminal maintenance Job has no metadata.name, so its \
             run outcome cannot be stamped as recorded. This is a kopiur bug; report it"
        )));
    };
    let body = Patch::Merge(serde_json::json!({
        "metadata": { "annotations": { RUN_OUTCOME_RECORDED_ANNOTATION: stamp } }
    }));
    job_api
        .patch(job_name, &PatchParams::default(), &body)
        .await?;
    Ok(next)
}

/// [`RUN_OUTCOME_RECORDED_ANNOTATION`] value for a Job whose run yielded the
/// lease: observed, deliberately not folded.
pub(super) const YIELDED_STAMP: &str = "Yielded";

/// [`fold_job_outcome`], then re-derive `Ready`/`LastRunSucceeded` from the
/// result right away. `manual` is the `status.manualRun` this pass just wrote
/// (if any) so the readiness fold sees it without waiting for the watch.
#[allow(clippy::too_many_arguments)]
pub(super) async fn record_job_outcome(
    api: &Api<Maintenance>,
    job_api: &Api<Job>,
    name: &str,
    maint: &Maintenance,
    mode: MaintenanceMode,
    job: &Job,
    verdict: RunVerdict,
    manual: Option<&ManualRunStatus>,
) -> Result<()> {
    let folded = fold_job_outcome(api, job_api, name, maint, mode, job, verdict).await?;
    if folded.is_none() && manual.is_none() {
        // Already folded (or a yielded run): nothing changed this pass, so
        // there is nothing to re-derive `Ready` from — skip the GET + write.
        return Ok(());
    }
    refresh_ready_after_outcome(api, name, maint, |st| {
        if let Some(next) = &folded {
            apply_run_outcome(st, mode, next);
        }
        if let Some(m) = manual {
            st.manual_run = Some(m.clone());
        }
    })
    .await
}

/// The unheld cron path's terminal-success arm: durably mark the slot handled
/// with the success outcome folded into the same patch
/// ([`record_handled_slot`] — its guard makes this exactly-once), then refresh
/// `Ready`/`LastRunSucceeded` from it right away.
pub(super) async fn record_slot_success(
    api: &Api<Maintenance>,
    name: &str,
    maint: &Maintenance,
    mode: MaintenanceMode,
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<()> {
    let Some(next) = record_handled_slot(api, name, maint, mode, slot, now).await? else {
        return Ok(());
    };
    refresh_ready_after_outcome(api, name, maint, |st| {
        apply_run_outcome(st, mode, &next);
        let block = match mode {
            MaintenanceMode::Quick => st.quick.as_mut(),
            MaintenanceMode::Full => st.full.as_mut(),
        };
        if let Some(block) = block {
            block.last_handled_at = Some(now.to_rfc3339());
        }
    })
    .await
}

fn parse_ts(raw: Option<&str>) -> Option<DateTime<Utc>> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn streak_of(run: Option<&RunStatus>) -> u32 {
    let raw = run.and_then(|r| r.consecutive_failures).unwrap_or(0).max(0);
    u32::try_from(raw).unwrap_or(u32::MAX)
}

/// Whether `run` records a success observed strictly after `after`.
fn succeeded_after(run: Option<&RunStatus>, after: Option<DateTime<Utc>>) -> bool {
    let Some(run) = run else {
        return false;
    };
    let succeeded = match &run.last_outcome {
        Some(RunVerdict::Succeeded) => true,
        Some(RunVerdict::Failed) | Some(RunVerdict::Unknown(_)) | None => false,
    };
    let latest = [run.last_handled_at.as_deref(), run.last_run_at.as_deref()]
        .into_iter()
        .filter_map(|ts| parse_ts(ts))
        .max();
    match (latest, after) {
        (Some(latest), Some(after)) => succeeded && latest > after,
        // No timestamp to order them by: cannot vouch for "later".
        (None, _) | (_, None) => false,
    }
}

/// The manual run's mode when it FAILED and no later run of that mode has
/// succeeded since.
fn unhealed_manual_failure(status: &MaintenanceStatus) -> Option<MaintenanceMode> {
    let manual = status.manual_run.as_ref()?;
    let failed = match manual.phase.as_ref()? {
        ManualRunPhase::Failed => true,
        ManualRunPhase::Succeeded | ManualRunPhase::Running | ManualRunPhase::Unknown(_) => false,
    };
    let mode = mover_mode(manual.mode?);
    let completed = parse_ts(manual.completed_at.as_deref());
    let healed = succeeded_after(run_status(Some(status), mode), completed);
    (failed && !healed).then_some(mode)
}

/// **Pure.** Reduce `status` to the shared [`RunHealth`]: `Failed` when the
/// latest quick OR full run failed (one never masks the other), or the latest
/// manual run failed and no later run of that mode succeeded. The streak is the
/// worst per-mode streak — `readiness.failureThreshold` counts quick and full
/// separately. `Unknown` (a verdict a newer build wrote) outranks a success but
/// never a failure; `None` until any run completes.
pub(super) fn maintenance_run_health(status: Option<&MaintenanceStatus>) -> RunHealth {
    let Some(status) = status else {
        return RunHealth {
            verdict: None,
            streak: 0,
            detail: String::new(),
        };
    };
    let mut failed: Vec<String> = Vec::new();
    let mut streak = 0u32;
    let mut unknown: Option<String> = None;
    let mut succeeded = false;
    for mode in [MaintenanceMode::Quick, MaintenanceMode::Full] {
        let run = run_status(Some(status), mode);
        match run.and_then(|r| r.last_outcome.as_ref()) {
            Some(RunVerdict::Failed) => {
                let s = streak_of(run).max(1);
                streak = streak.max(s);
                failed.push(format!("{} maintenance ({s} in a row)", mode_key(mode)));
            }
            Some(RunVerdict::Succeeded) => succeeded = true,
            Some(RunVerdict::Unknown(raw)) => unknown = unknown.or(Some(raw.clone())),
            None => {}
        }
    }
    if let Some(mode) = unhealed_manual_failure(status) {
        let already = run_status(Some(status), mode)
            .and_then(|r| r.last_outcome.as_ref())
            .is_some_and(|v| *v == RunVerdict::Failed);
        streak = streak.max(streak_of(run_status(Some(status), mode)).max(1));
        if !already {
            failed.push(format!("the manual {} maintenance run", mode_key(mode)));
        }
    }
    let verdict = match (failed.is_empty(), unknown, succeeded) {
        (false, _, _) => Some(RunVerdict::Failed),
        (true, Some(raw), _) => Some(RunVerdict::Unknown(raw)),
        (true, None, true) => Some(RunVerdict::Succeeded),
        (true, None, false) => None,
    };
    let streak = match verdict {
        Some(RunVerdict::Failed) => streak,
        Some(RunVerdict::Succeeded) | Some(RunVerdict::Unknown(_)) | None => 0,
    };
    RunHealth {
        verdict,
        streak,
        detail: failed.join(", "),
    }
}
