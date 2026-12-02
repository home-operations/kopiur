//! **Pure** slot decisions: whether a pinned slot fires, is skipped past its
//! deadline, or waits ([`SlotDisposition`]), and the `runOnCreate` decision.

use chrono::{DateTime, Utc};

use kopiur_api::{ConcurrencyPolicy, ScheduleSpec};

#[cfg(doc)]
use super::replace_plan;
use super::should_fire_now;

/// Whether the `starting_deadline_seconds` has been missed for a slot (the slot
/// is too old to still run). `None` deadline means "never expires."
pub fn missed_deadline(
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
    starting_deadline_seconds: Option<i64>,
) -> bool {
    match starting_deadline_seconds {
        Some(d) => (now - slot).num_seconds() > d,
        None => false,
    }
}

/// Whether a new run may start given the concurrency policy and whether a run
/// is currently active. `Forbid` skips when active; `Allow`/`Replace` proceed.
///
/// `Replace` returning `true` here is deliberate and is only half the answer:
/// it means "a due slot is not simply skipped", not "fire unconditionally".
/// What the replacement actually does with the in-flight run — and the two
/// cases where it must NOT fire after all (an unreadable-phase child, and a
/// child parked behind the repository concurrency cap) — is decided by
/// [`replace_plan`], which the reconciler consults before it commits the Fire.
pub fn concurrency_allows(policy: ConcurrencyPolicy, run_active: bool) -> bool {
    match policy {
        ConcurrencyPolicy::Forbid => !run_active,
        ConcurrencyPolicy::Allow | ConcurrencyPolicy::Replace => true,
    }
}

/// The three-way outcome for a pinned slot. An exhaustive `match` on this is what
/// keeps the reconciler honest: the old boolean `should_create_backup` collapsed
/// "expired past `startingDeadlineSeconds`" into "don't fire", and the caller's
/// wait branch then computed `(slot - now)` for a PAST slot — a 1-second requeue
/// loop, forever, with `nextSchedule` stuck on the expired slot (#345 / M1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotDisposition {
    /// The slot is due and may fire now.
    Fire,
    /// The slot is due but expired past `startingDeadlineSeconds`: skip it and
    /// re-pin `nextSchedule` forward (mirrors CronJob missed-slot semantics).
    /// Deadline expiry deliberately wins over `Forbid`+active: a slot a long
    /// run pushed past its deadline is skipped, not queued.
    SkipExpired,
    /// Not due yet, suspended, or held by `concurrencyPolicy: Forbid` — keep the
    /// pin and wait. A `Forbid`-held due slot (no deadline) stays pinned and
    /// fires when the active run finishes: the one-shot catch-up.
    Wait,
}

/// What to do with the pinned slot right now, combining `suspend`, the slot being
/// due, the deadline, and concurrency. Pure decision.
pub fn slot_disposition(
    schedule: &ScheduleSpec,
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
    run_active: bool,
) -> SlotDisposition {
    if schedule.suspend {
        return SlotDisposition::Wait;
    }
    if !should_fire_now(slot, now) {
        return SlotDisposition::Wait;
    }
    if missed_deadline(slot, now, schedule.starting_deadline_seconds) {
        return SlotDisposition::SkipExpired;
    }
    if concurrency_allows(schedule.concurrency_policy, run_active) {
        SlotDisposition::Fire
    } else {
        SlotDisposition::Wait
    }
}

/// Whether the schedule should produce any `Snapshot` at all right now. Thin
/// boolean view over [`slot_disposition`] (kept for call sites and tests that
/// only care about the fire decision).
pub fn should_create_backup(
    schedule: &ScheduleSpec,
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
    run_active: bool,
) -> bool {
    slot_disposition(schedule, slot, now, run_active) == SlotDisposition::Fire
}

/// Whether a freshly-created schedule should fire one backup immediately on
/// creation (`runOnCreate`), rather than waiting for the first cron slot. Pure
/// decision: true only when `runOnCreate` is set, the schedule is not suspended,
/// and no run has happened yet. The `already_ran` guard makes it idempotent —
/// once the first run is recorded in `status.lastSchedule`, this returns false,
/// so a retried/re-entered first reconcile never double-fires.
pub fn should_run_on_create(schedule: &ScheduleSpec, already_ran: bool) -> bool {
    schedule.run_on_create && !schedule.suspend && !already_ran
}
