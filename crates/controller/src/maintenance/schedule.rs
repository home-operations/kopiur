//! The **pure** scheduling kernel: which mode is due, the per-mode cron slot, the
//! handled-slot anchor, and the next wakeup.

use crate::error::Result;
use crate::io;
use crate::snapshot_schedule::{
    SLOT_REQUEUE_CAP as REQUEUE_CAP, SLOT_REQUEUE_RUNNING as REQUEUE_RUNNING, cron_spec_slot,
    sleep_until_slot,
};
use chrono::{DateTime, Utc};
use kopiur_api::Maintenance;
use kopiur_api::common::ScheduleDefaults;
use kopiur_api::maintenance::RunStatus;
use kopiur_kopia::MaintenanceMode;
use kube::{Api, ResourceExt};
use std::time::Duration;

/// Choose the maintenance pass due now, preferring full (it subsumes quick).
/// Returns the mode and its scheduled slot, or `None` if nothing is due.
/// `repo_defaults` is the target repository's `scheduleDefaults` (GitHub #174 item
/// 3), the last cascade level for both timezone and jitter (see [`slot_for`]).
pub(super) fn due_mode(
    maint: &Maintenance,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Option<(MaintenanceMode, DateTime<Utc>)> {
    for mode in [MaintenanceMode::Full, MaintenanceMode::Quick] {
        if let Ok(slot) = slot_for(maint, mode, mode_after(maint, mode, now), repo_defaults)
            && now >= slot
        {
            return Some((mode, slot));
        }
    }
    None
}

/// The instant after which to search for `mode`'s next slot: the later of its
/// last *run* (mover actually ran maintenance) and its last *handled*
/// observation (terminal-success Job seen — covers yields, which deliberately
/// do not move `lastRunAt`). Falls back to a year before `now` so the first-ever
/// reconcile fires immediately.
pub(super) fn mode_after(
    maint: &Maintenance,
    mode: MaintenanceMode,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    match (last_run_at(maint, mode), last_handled_at(maint, mode)) {
        (Some(run), Some(handled)) => run.max(handled),
        (Some(run), None) => run,
        (None, Some(handled)) => handled,
        (None, None) => now - chrono::Duration::days(365),
    }
}

/// The next cron slot for `mode` strictly after `after` (croner + jitter, seeded
/// by the CR UID for a stable per-replica spread). `repo_defaults` is the target
/// repository's `scheduleDefaults` (GitHub #174 item 3), the inherited fallback for
/// BOTH the timezone and the jitter window.
///
/// Jitter inheritance note: the operator-managed `Maintenance` carries the
/// materialized quick-30m / full-1h windows from
/// [`kopiur_api::default_maintenance_schedule`] in its own spec, so those count as
/// "own" and a repository default does NOT override them. Inheritance only fills a
/// GENUINELY absent per-cron `jitter` — an externally-authored `Maintenance`, or a
/// repository whose `spec.maintenance.schedule` override omits it.
pub(super) fn slot_for(
    maint: &Maintenance,
    mode: MaintenanceMode,
    after: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Result<DateTime<Utc>> {
    let seed = maint.uid().unwrap_or_else(|| maint.name_any());
    let spec = match mode {
        MaintenanceMode::Quick => &maint.spec.schedule.quick,
        MaintenanceMode::Full => &maint.spec.schedule.full,
    };
    // Per-cron `timezone` wins; else the schedule-level shared timezone; else the
    // target repository's `scheduleDefaults`; else UTC (jitter: own, else repo).
    let shared_tz = maint.spec.schedule.timezone.as_deref();
    cron_spec_slot(&seed, spec, shared_tz, after, repo_defaults)
}

/// Parse `status.<mode>.lastRunAt` (RFC3339) into a `DateTime<Utc>`.
pub(super) fn last_run_at(maint: &Maintenance, mode: MaintenanceMode) -> Option<DateTime<Utc>> {
    let status = maint.status.as_ref()?;
    let run = match mode {
        MaintenanceMode::Quick => status.quick.as_ref(),
        MaintenanceMode::Full => status.full.as_ref(),
    }?;
    run.last_run_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// Parse `status.<mode>.lastHandledAt` (RFC3339) into a `DateTime<Utc>`.
pub(super) fn last_handled_at(maint: &Maintenance, mode: MaintenanceMode) -> Option<DateTime<Utc>> {
    let status = maint.status.as_ref()?;
    let run = match mode {
        MaintenanceMode::Quick => status.quick.as_ref(),
        MaintenanceMode::Full => status.full.as_ref(),
    }?;
    run.last_handled_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// Durably record that `mode`'s cron `slot` was handled to a terminal-success
/// Job (real run OR yield). Merge-patches only the per-mode `lastHandledAt`
/// plus the #871 outcome fields `lastOutcome`/`consecutiveFailures` (the mover
/// owns `lastRunAt`/stats), guarded so repeat reconciles of the same
/// finished Job are status no-ops (G6) — the stamp only moves when a NEWER slot
/// than the recorded anchor was handled.
///
/// The recorded value is `now` (the observation instant), NOT the slot: a
/// first-ever slot sits ~a year in the past (the [`mode_after`] lookback), and
/// anchoring there would leave the next slot still in the past — a yield-only
/// Maintenance would march through the whole historic backlog one Job at a
/// time. Stamping `now` gives the same catch-up-once semantics as the mover's
/// `lastRunAt = now` on a real run.
///
/// Returns the folded run block when it folded an outcome (`None` on a repeat
/// observation, or a yielded run — stamped handled, outcome untouched). It does not touch `Ready` — the held-behind-repository path
/// calls it too, and a hold keeps precedence; the unheld caller refreshes
/// readiness itself ([`super::refresh_ready_after_outcome`]).
pub(super) async fn record_handled_slot(
    api: &Api<Maintenance>,
    name: &str,
    maint: &Maintenance,
    mode: MaintenanceMode,
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Option<RunStatus>> {
    // Already anchored past this slot (this finished Job was seen before) —
    // a repeat observation must not churn status.
    if last_handled_at(maint, mode).is_some_and(|at| at >= slot) {
        return Ok(None);
    }
    let handled = serde_json::json!(now.to_rfc3339());
    // #871: a YIELDED run (lease held by another owner) did no GC/compaction:
    // it is not a success, so it must neither reset the failure streak nor
    // claim `lastOutcome: Succeeded`. The slot is still marked handled — the
    // re-fire guard needs it.
    if super::run_yielded(api, name, maint).await {
        let body = serde_json::json!({ super::mode_key(mode): { "lastHandledAt": handled } });
        io::patch_status(api, name, body).await?;
        return Ok(None);
    }
    // A real success is this mode's latest completed run. Fold it in the SAME
    // patch as the handled stamp, so the guard above makes the outcome fold
    // exactly-once too (a repeat observation never re-records).
    let next = super::record_run_outcome(
        super::run_status(maint.status.as_ref(), mode),
        kopiur_api::common::RunVerdict::Succeeded,
    );
    let mut body = super::run_outcome_patch_healing(maint.status.as_ref(), mode, &next);
    body[super::mode_key(mode)]["lastHandledAt"] = handled;
    io::patch_status(api, name, body).await?;
    Ok(Some(next))
}

/// How long until the controller should reconcile again. When `handled` is set,
/// that mode's clock is advanced past the just-handled slot (so a *yield*, which
/// does not move `lastRunAt`, still doesn't immediately re-fire the same slot);
/// the other mode is measured from its own `lastRunAt`. The result is floored at
/// the running cadence and capped by the caller.
pub(super) fn next_wakeup(
    maint: &Maintenance,
    now: DateTime<Utc>,
    handled: Option<(MaintenanceMode, DateTime<Utc>)>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Duration {
    let mut earliest: Option<DateTime<Utc>> = None;
    for mode in [MaintenanceMode::Quick, MaintenanceMode::Full] {
        let after = match handled {
            Some((hm, hs)) if hm == mode => hs,
            _ => mode_after(maint, mode, now),
        };
        if let Ok(slot) = slot_for(maint, mode, after, repo_defaults) {
            earliest = Some(earliest.map_or(slot, |e| e.min(slot)));
        }
    }
    // A slot already due (or schedules failed to parse): re-check soon.
    sleep_until_slot(earliest, now, REQUEUE_RUNNING, REQUEUE_CAP)
}

/// Cap a requeue so the lease/health/readiness is re-evaluated even when the next
/// slot is far out (G8).
pub(super) fn cap(d: Duration) -> Duration {
    d.min(REQUEUE_CAP)
}
