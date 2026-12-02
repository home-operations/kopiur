//! Pure cron-slot math shared by every schedule-driven reconciler: the
//! `SnapshotSchedule` itself ([`next_fire`]), and the per-`CronSpec` consumers —
//! `Maintenance`, `SnapshotPolicy` verification, `RepositoryReplication` and
//! `SnapshotReplication` ([`cron_spec_slot`] + [`sleep_until_slot`]).
//!
//! One home so the timezone/jitter inheritance cascade and the requeue clamp can
//! never drift between reconcilers (they did: the same body was copied four
//! times).

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use kopiur_api::common::{CronSpec, ScheduleDefaults, effective_jitter, resolve_tz_with_default};
use kopiur_api::{jitter, parse_go_duration};

use crate::error::{Error, Result};

/// Requeue while a schedule-driven Job is in flight (poll for terminal state);
/// also the floor of every "sleep until the next slot" requeue.
pub(crate) const SLOT_REQUEUE_RUNNING: StdDuration = StdDuration::from_secs(30);
/// Upper bound on any schedule-driven requeue, so readiness/leases/specs are
/// re-evaluated even when the next slot is hours away (aligned with the operator
/// heartbeat).
pub(crate) const SLOT_REQUEUE_CAP: StdDuration = StdDuration::from_secs(1800);

/// Compute the next fire time at or after `after`, applying deterministic
/// jitter (ADR §4.1). `H` tokens are resolved first via `jitter::substitute_h`,
/// then the cron's next slot is found, then a per-`(seed, slot)` offset within
/// the `jitter` window is added.
///
/// `seed` should be the schedule's UID (stable across replicas/restarts).
/// Returns an [`Error::InvalidSchedule`] if the (post-substitution) cron fails
/// to parse — defensive, since the webhook validates shape at admission.
pub fn next_fire(
    cron_expr: &str,
    jitter_window: Option<StdDuration>,
    seed: &str,
    after: DateTime<Utc>,
    tz: Tz,
) -> Result<DateTime<Utc>> {
    let resolved = jitter::substitute_h(cron_expr, seed);
    let cron = jitter::cron_parser()
        .parse(&resolved)
        .map_err(|e| Error::InvalidSchedule(format!("{resolved}: {e}")))?;
    // Evaluate the cron in the target zone so a wall-clock field like `0 2 * * *`
    // means 02:00 *there* (DST-correct), then convert the chosen instant back to UTC
    // for storage/requeue. Jitter is a tz-independent offset on the resolved instant.
    let after_local = after.with_timezone(&tz);
    let slot = cron
        .find_next_occurrence(&after_local, false)
        .map_err(|e| Error::InvalidSchedule(format!("no next occurrence for {resolved}: {e}")))?;
    let offset = match jitter_window {
        Some(w) => jitter::offset(seed, slot.timestamp(), w),
        None => StdDuration::ZERO,
    };
    let slot =
        slot + chrono::Duration::from_std(offset).unwrap_or_else(|_| chrono::Duration::zero());
    Ok(slot.with_timezone(&Utc))
}

/// Whether a slot is due to fire at `now` (i.e. the scheduled time has arrived).
pub fn should_fire_now(slot: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now >= slot
}

/// The next slot of one [`CronSpec`] strictly after `after`, seeded by `seed`
/// (the CR UID, for a stable per-replica spread).
///
/// Timezone cascade: the cron's own `timezone`, else `shared_tz` (a
/// schedule-level zone shared by sibling crons — `Maintenance`'s
/// `spec.schedule.timezone`; `None` for single-cron owners), else the target
/// repository's `scheduleDefaults.timezone`, else UTC. Jitter cascade: the cron's
/// own `jitter`, else the repository's `scheduleDefaults.jitter`, else none.
pub fn cron_spec_slot(
    seed: &str,
    spec: &CronSpec,
    shared_tz: Option<&str>,
    after: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Result<DateTime<Utc>> {
    let jitter = effective_jitter(
        spec.jitter.as_deref(),
        repo_defaults.and_then(|d| d.jitter.as_deref()),
    )
    .as_deref()
    .and_then(parse_go_duration);
    let own_tz = spec.timezone.as_deref().or(shared_tz);
    let tz = resolve_tz_with_default(own_tz, repo_defaults.and_then(|d| d.timezone.as_deref()));
    next_fire(&spec.cron, jitter, seed, after, tz)
}

/// How long to sleep until `slot`: the time left, clamped to `[floor, cap]`.
/// A slot that is not in the future (already due) or absent (no parsable
/// schedule) yields `floor` — re-check promptly.
pub fn sleep_until_slot(
    slot: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    floor: StdDuration,
    cap: StdDuration,
) -> StdDuration {
    match slot {
        Some(slot) if slot > now => (slot - now).to_std().unwrap_or(cap).min(cap).max(floor),
        _ => floor,
    }
}
