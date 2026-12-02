//! The `SnapshotSchedule` reconciler — *when* a backup runs (ADR §4.1).
//!
//! ## Timing: requeue-based, not a `tokio::interval` task (decision)
//!
//! We compute the next wall-clock slot during each reconcile and return
//! `Action::requeue(time_until_slot)`. When that requeue fires, we check whether
//! the slot is due and, if so, create a `Snapshot` CR; then we recompute and
//! requeue again. This is **HA-safe and restart-safe**: there is no per-schedule
//! background task to leak, leader election ([`crate::leader`], `--leader-elect`,
//! on by default in the chart) ensures only the Lease-holding replica runs any
//! reconciler at all, and a restart simply recomputes the same wall-clock slot.
//! A `tokio::interval` task per schedule would duplicate across replicas and
//! strand on restart. (ADR §4.1 anchors on `cron(now)`.)
//!
//! The scheduling kernel here is **pure**: [`next_fire`] computes the jittered
//! next slot deterministically (reusing `api::jitter`), and [`should_fire_now`]
//! / [`concurrency_allows`] are clock-free decisions, so they are unit-tested
//! without a cluster.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use kube::api::{ListParams, Patch, PatchParams};
use kube::runtime::controller::Action;
use kube::runtime::reflector::ObjectRef;
use kube::{Api, ResourceExt};

use kopiur_api::common::{
    DeletionPolicy, PolicyRef, RepositoryRef, ScheduleDefaults, ScheduleDeletePolicy,
    ScheduleJitterResolution, TimezoneAmbiguity, effective_timezone, repo_key,
    resolve_schedule_jitter, resolve_tz,
};
use kopiur_api::snapshot::{PrunedBy, SnapshotSpec};
use kopiur_api::{
    ConcurrencyPolicy, ScheduleSpec, Snapshot, SnapshotPolicy, SnapshotSchedule, jitter, validate,
};
use std::collections::BTreeMap;

use crate::consts::ORIGIN_LABEL;
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io;

/// Requeue while a `SnapshotSchedule` is held by a run whose phase this build
/// cannot read (`ScheduleRunnable=False`). The ordinary concurrency wait
/// requeues at the 1s floor because it expects the run to finish in seconds;
/// this hold cannot clear until an operator acts, so a 1s cadence would spin the
/// reconciler (and re-log) forever. 10 min keeps the warning recurring often
/// enough to be noticed without becoming the noise.
const UNREADABLE_RUN_HOLD_REQUEUE: StdDuration = StdDuration::from_secs(10 * 60);

/// Requeue while a due slot is held by a run this schedule did not start
/// (`HeldByOtherRun=True`, #584). The schedule OWNS its own children, so their
/// status changes wake it at once; a manual or other-schedule run is not owned,
/// so nothing wakes the schedule when it finishes. Poll instead — often enough
/// that the held slot fires soon after, rarely enough not to spin for the hours
/// a large backup can take.
const OTHER_RUN_HOLD_REQUEUE: StdDuration = StdDuration::from_secs(15);

/// Parse Go-style duration strings used in the CRD (`30m`, `1h`, `90s`).
/// Re-exported from `kopiur-api` so the admission validator and every
/// reconciler (schedules, maintenance, replication, restore `waitTimeout`)
/// parse the exact same grammar.
pub use kopiur_api::parse_go_duration;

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

/// What a pinned `nextSchedule` recorded about *how* its wall-clock slot was
/// computed — the inputs to [`next_fire`] that can change underneath a pin: the
/// timezone and jitter window (either may be INHERITED from the target repository's
/// `scheduleDefaults`) and the schedule's own cron expression. Each is `None` on
/// legacy pins written before the respective field existed.
///
/// A struct rather than adjacent `Option<&str>` parameters: they are the same
/// type and would silently swap at a call site.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinnedSlot<'a> {
    /// `status.nextSchedule.timezone` — the IANA zone the cron was evaluated in.
    pub timezone: Option<&'a str>,
    /// `status.nextSchedule.jitter` — the Go-style jitter window the slot was
    /// spread by (`None` also means "this slot carried no jitter").
    pub jitter: Option<&'a str>,
    /// `status.nextSchedule.cron` — the `spec.schedule.cron` the slot was computed
    /// from. Never inherited: it is the schedule's own spec value.
    pub cron: Option<&'a str>,
}

/// **Pure.** Whether a pinned `nextSchedule` slot must be recomputed because the
/// effective cron *timing inputs* changed since it was pinned: the timezone
/// (`pinned.timezone` vs `effective_tz`) or the deterministic jitter window
/// (`pinned.jitter` vs `effective_jitter`). Either may change without any edit to
/// this `SnapshotSchedule` — both are inherited from the target repository's
/// `scheduleDefaults` when the schedule doesn't set its own — so without this the
/// edit would only take effect an arbitrary slot later.
///
/// Determinism guard, applied to BOTH inputs independently: returns `false` for an
/// equal value AND for an absent recorded value, so the steady state never
/// recomputes — no jitter churn on every reconcile, and no one-time churn for
/// schedules upgraded across the addition of either field. A recompute is triggered
/// only by an observed, recorded value that actually differs.
///
/// The jitter comparison is on the PARSED window, not the raw string, so a
/// re-spelling (`60m` → `1h`) is correctly seen as unchanged: a needless recompute
/// is not free — it re-anchors `next_fire` at `now`, which can skip a slot whose
/// jitter offset has not yet elapsed.
///
/// The cron arm (#545) compares `pinned.cron` against `effective_cron` (the live
/// `spec.schedule.cron`) with whitespace normalized, for the same reason: re-spacing
/// `0  3 * * *` is not an edit. It shares the absent-means-unchanged rule, and for
/// this field that rule is load-bearing, not just churn avoidance. Helm never
/// upgrades a chart's `crds/` directory, so an apiserver can keep serving a
/// `SnapshotSchedule` schema that predates `nextSchedule.cron` — and a structural
/// schema PRUNES unknown fields. On such a cluster every pin this controller writes
/// comes back without `cron`. If "absent" meant "recompute", every reconcile would
/// re-pin the slot forward from `now`, and the schedule would never fire again.
pub fn pin_needs_recompute(
    effective_cron: &str,
    pinned: PinnedSlot<'_>,
    effective_tz: Tz,
    effective_jitter: Option<&str>,
) -> bool {
    let tz_changed = pinned.timezone.is_some_and(|p| p != effective_tz.name());
    let jitter_changed = pinned
        .jitter
        .is_some_and(|p| jitter_window(Some(p)) != jitter_window(effective_jitter));
    let cron_changed = pinned
        .cron
        .is_some_and(|p| normalize_cron(p) != normalize_cron(effective_cron));
    tz_changed || jitter_changed || cron_changed
}

/// A cron expression with runs of whitespace collapsed to single spaces, so the
/// pin comparison sees `0  3 * * *` and `0 3 * * *` as the same schedule.
fn normalize_cron(cron: &str) -> String {
    cron.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Test helper: a repository `scheduleDefaults` carrying ONLY a timezone — the
/// pre-jitter shape, and therefore the byte-identical-regression baseline every
/// consumer's inheritance test is written against. Lives beside the scheduling
/// kernel (`next_fire`, `parse_go_duration`) that all five cron consumers import,
/// so there is one definition rather than five.
#[cfg(test)]
pub(crate) fn tz_defaults(timezone: &str) -> ScheduleDefaults {
    ScheduleDefaults {
        timezone: Some(timezone.to_string()),
        jitter: None,
    }
}

/// Test helper: a repository `scheduleDefaults` carrying ONLY a jitter window.
#[cfg(test)]
pub(crate) fn jitter_defaults(jitter: &str) -> ScheduleDefaults {
    ScheduleDefaults {
        timezone: None,
        jitter: Some(jitter.to_string()),
    }
}

/// Parse a raw jitter string into the window [`next_fire`] consumes. One place, so
/// the pin comparison and the actual slot computation can never disagree about what
/// a given string means (an unparseable value is no jitter — the webhook rejects
/// those at admission, at both the schedule and the `scheduleDefaults` level).
fn jitter_window(raw: Option<&str>) -> Option<StdDuration> {
    raw.and_then(parse_go_duration)
}

/// Outcome of resolving a `SnapshotSchedule`'s effective cron timing inputs
/// (timezone AND jitter window) for one reconcile. Distinguishes a genuine
/// resolution (referents read successfully) from a **degraded** pass (a referent
/// GET/list failed, or a matched policy/repo was missing) so the caller can honor
/// the invariant that *a transient referent failure must never invalidate an
/// established pin*: without this distinction the old `(Tz::UTC, None)`-on-failure
/// return was indistinguishable from a genuinely-resolved UTC, so an apiserver blip
/// would flap a `Europe/Berlin` pin to UTC timing and back. Jitter rides in the same
/// value rather than a parallel one precisely so it inherits that guarantee.
/// Internal to the reconciler — not serialized, so the status schema is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScheduleResolution {
    /// Referents were read. `tz` is the effective zone and `ambiguity` is `Some` when
    /// matched policies' repositories disagreed on their timezone default (UTC in
    /// effect + a warn-only status condition); `jitter` is the effective window
    /// (`None` = no jitter, which is also where a jitter *disagreement* lands — it is
    /// warn-logged at resolution time rather than surfaced as a condition).
    Resolved {
        tz: Tz,
        ambiguity: Option<TimezoneAmbiguity>,
        jitter: Option<String>,
    },
    /// Resolution could not complete this reconcile (referent GET/list failure or a
    /// missing policy/repo). The controller keeps an established pin untouched and
    /// only self-heals a *first* pin.
    ///
    /// `own_tz` / `own_jitter` carry the schedule's OWN `spec.schedule.timezone` /
    /// `spec.schedule.jitter` when it set them. **An own value is not a lookup
    /// result**, so those halves are NOT degraded — only the genuinely inherited
    /// ones are unknown. Both are carried for the same reason and must stay
    /// symmetric: a schedule whose policy/repository is momentarily unreadable (a
    /// routine GitOps bundle-apply ordering, and a lookup this reconciler now makes
    /// for the jitter half even when the timezone is explicit) would otherwise
    /// first-pin UTC / UN-jittered instead of what the user wrote down, and an
    /// explicit EDIT to either would not invalidate its pin.
    ///
    /// The jitter half is the sharper of the two: because [`pin_needs_recompute`]'s
    /// jitter arm is `is_some_and` on the PINNED side (the upgrade-churn rule), a
    /// first pin that recorded no window is never revisited on recovery — so an
    /// un-jittered self-heal pin for a schedule that explicitly asked for jitter
    /// would be PERMANENT for that pin, which is exactly the stampede jitter exists
    /// to prevent.
    Degraded {
        own_tz: Option<Tz>,
        own_jitter: Option<String>,
    },
}

/// The cron timing inputs a slot is computed and pinned with for one reconcile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EffectiveSchedule {
    tz: Tz,
    ambiguity: Option<TimezoneAmbiguity>,
    jitter: Option<String>,
    /// The `spec.schedule.cron` the slot is computed from, recorded on the pin so
    /// a later edit to it is detected ([`pin_needs_recompute`]'s cron arm).
    cron: String,
}

impl EffectiveSchedule {
    /// The parsed window to hand [`next_fire`].
    fn window(&self) -> Option<StdDuration> {
        jitter_window(self.jitter.as_deref())
    }

    /// The `status.nextSchedule` object to pin. `jitter` is emitted as JSON `null`
    /// when no jitter applies, which — under the merge patch `io::patch_status`
    /// issues — DELETES a stale recorded window rather than leaving it to
    /// (incorrectly) invalidate every future pin. `cron` is always written, so
    /// every pin site (recompute, skip-expired, fire, first pin) records it.
    fn pin_json(&self, at: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "at": at.to_rfc3339(),
            "timezone": self.tz.name(),
            "jitter": self.jitter,
            "cron": self.cron,
        })
    }
}

/// **Pure.** Decide the effective timing inputs, ambiguity signal, and whether the
/// pinned `nextSchedule` slot must be recomputed, given the pin's recorded values
/// (`pinned`) and this reconcile's [`ScheduleResolution`]. Exhaustive over the
/// resolution — no `_ =>`:
///
/// - `Resolved { .. }`: the pin is invalidated iff a recorded value actually differs
///   (via [`pin_needs_recompute`]); the resolved zone/window/ambiguity flow on to the
///   re-pin and status.
/// - `Degraded { own_tz, own_jitter }`: a transient referent failure must **never**
///   invalidate an established pin *on the halves it could not read*, so each
///   INHERITED half is held at the pin's own recorded value and is structurally
///   incapable of triggering a recompute (it is masked to absent on both sides of
///   the comparison). A half the schedule set ITSELF needed no lookup, so it stays
///   authoritative and an edit to it still invalidates the pin — unchanged from
///   before jitter inheritance made this function reachable while degraded. A legacy
///   pin with no recorded zone and no own zone resolves to UTC via [`resolve_tz`].
///   No ambiguity is asserted while degraded.
fn resolve_pinned_slot(
    cron: &str,
    pinned: PinnedSlot<'_>,
    resolution: &ScheduleResolution,
) -> (EffectiveSchedule, bool) {
    match resolution {
        ScheduleResolution::Resolved {
            tz,
            ambiguity,
            jitter,
        } => (
            EffectiveSchedule {
                tz: *tz,
                ambiguity: ambiguity.clone(),
                jitter: jitter.clone(),
                cron: cron.to_string(),
            },
            pin_needs_recompute(cron, pinned, *tz, jitter.as_deref()),
        ),
        ScheduleResolution::Degraded { own_tz, own_jitter } => {
            // Per half: the schedule's own value if it set one (authoritative — no
            // lookup was needed), else the pin's own recorded value (held, because
            // this pass could not read what it would have inherited).
            let tz = own_tz.unwrap_or_else(|| resolve_tz(pinned.timezone));
            let jitter = own_jitter
                .clone()
                .or_else(|| pinned.jitter.map(str::to_string));
            // Mask each INHERITED half to absent on the pinned side: an absent
            // recorded value never recomputes, so an unreadable referent cannot move
            // the pin. An OWN half is compared for real. The cron is never
            // inherited — it is the schedule's own spec value, read without any
            // lookup — so it is never masked: a cron edit invalidates the pin even
            // on a degraded pass.
            let masked = PinnedSlot {
                timezone: own_tz.and(pinned.timezone),
                jitter: own_jitter.as_ref().and(pinned.jitter),
                cron: pinned.cron,
            };
            let needs_recompute = pin_needs_recompute(cron, masked, tz, jitter.as_deref());
            (
                EffectiveSchedule {
                    tz,
                    ambiguity: None,
                    jitter,
                    cron: cron.to_string(),
                },
                needs_recompute,
            )
        }
    }
}

/// **Pure.** The timing inputs to pin on the FIRST reconcile (no pin recorded yet).
/// Exhaustive over [`ScheduleResolution`] — no `_ =>`:
/// - `Resolved { .. }`: pin that zone and window (and surface any ambiguity).
/// - `Degraded { own_tz, own_jitter }`: pin each half the schedule set ITSELF (no
///   lookup was needed for those), and self-heal the inherited ones — UTC, no
///   jitter. Once referents recover, the pinned-slot branch recomputes into the
///   inherited zone/window (then stabilizes — see [`resolve_pinned_slot`]).
///
///   Pinning `own_jitter` here rather than `None` is load-bearing, not tidiness:
///   [`pin_needs_recompute`]'s jitter arm only fires on a PINNED window that
///   differs, so a first pin that recorded none is never revisited — an
///   un-jittered self-heal would be permanent for a schedule that explicitly asked
///   for a window.
fn first_pin(cron: &str, resolution: &ScheduleResolution) -> EffectiveSchedule {
    match resolution {
        ScheduleResolution::Resolved {
            tz,
            ambiguity,
            jitter,
        } => EffectiveSchedule {
            tz: *tz,
            ambiguity: ambiguity.clone(),
            jitter: jitter.clone(),
            cron: cron.to_string(),
        },
        ScheduleResolution::Degraded { own_tz, own_jitter } => EffectiveSchedule {
            tz: own_tz.unwrap_or(Tz::UTC),
            ambiguity: None,
            jitter: own_jitter.clone(),
            cron: cron.to_string(),
        },
    }
}

/// The `TimezoneDefaultAmbiguous` condition's current truthiness on `schedule.status`
/// (absent condition = not ambiguous). Lets the not-due path skip a status patch when
/// the freshly-computed ambiguity state already matches what's recorded — steady state
/// stays patch-free (no watch churn), while a resolved or newly-arisen ambiguity is
/// corrected promptly instead of lingering until the next fire.
fn recorded_tz_ambiguous(schedule: &SnapshotSchedule) -> bool {
    schedule
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|c| c.type_ == crate::consts::SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION)
        .is_some_and(|c| c.status == "True")
}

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

/// Whether a `SnapshotPolicy` with the given `labels` matches a `policySelector`
/// (ADR-0005 §10). Pure decision (the `Api::list` IO is the caller's).
///
/// The matcher itself is [`kopiur_api::expand::labels_match_selector`], where the
/// web UI can reach it too: it answers "which schedules fire this policy?" for
/// the policy detail screen, and a second copy over there implemented only
/// `matchLabels`. This alias keeps the schedule-shaped name at the call sites
/// that read best with it.
pub use kopiur_api::expand::labels_match_selector as policy_matches_selector;

/// Whether a freshly-created schedule should fire one backup immediately on
/// creation (`runOnCreate`), rather than waiting for the first cron slot. Pure
/// decision: true only when `runOnCreate` is set, the schedule is not suspended,
/// and no run has happened yet. The `already_ran` guard makes it idempotent —
/// once the first run is recorded in `status.lastSchedule`, this returns false,
/// so a retried/re-entered first reconcile never double-fires.
pub fn should_run_on_create(schedule: &ScheduleSpec, already_ran: bool) -> bool {
    schedule.run_on_create && !schedule.suspend && !already_ran
}

/// The kstatus Ready conditions for a `SnapshotSchedule` (ADR-0005 §2). A schedule
/// has no phase; it's `Ready` whenever it has reconciled — whether actively
/// scheduling or correctly `suspend`ed (a paused schedule is healthy, not stalled).
/// `ambiguity` is `Some` when the schedule inherits its timezone but its target
/// policies' repositories disagree on the zone (UTC in effect) — surfaced as a
/// warn-only [`consts::SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION`] recommending an
/// explicit `spec.schedule.timezone`; `None` clears it back to the resolved state.
/// Returns the `conditions` + `observedGeneration` to merge into a status patch.
/// Existing conditions are preserved by [`io::set_ready`]'s upsert.
fn schedule_ready_status(
    schedule: &SnapshotSchedule,
    ambiguity: Option<&TimezoneAmbiguity>,
    hold: Option<ScheduleHold<'_>>,
    fanout_cap: Option<&[FanoutCapSkip]>,
) -> (serde_json::Value, i64) {
    use crate::consts::{
        BLOCKED_ON_UNREADABLE_RUN_REASON, FANOUT_TOO_LARGE_REASON, FANOUT_WITHIN_CAP_REASON,
        SCHEDULE_FANOUT_CAPPED_CONDITION, SCHEDULE_RUNNABLE_CONDITION,
        SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION, SCHEDULE_TIMEZONE_AMBIGUOUS_REASON,
        SCHEDULE_TIMEZONE_RESOLVED_REASON,
    };
    use kopiur_api::consts::{
        REPLACEMENT_NOT_HELD_REASON, SCHEDULE_REPLACEMENT_HELD_CONDITION,
        WAITING_FOR_REPOSITORY_SLOT_REASON,
    };
    // Split the one hold into the independent conditions it feeds, so each
    // is written from a single place with BOTH polarities (a set-only condition
    // would report a resolved outage forever). Exhaustive over `ScheduleHold`.
    let (blocked, parked, other) = match hold {
        None => (None, None, None),
        Some(ScheduleHold::Unreadable(b)) => (Some(b), None, None),
        Some(ScheduleHold::ParkedRun(name)) => (None, Some(name), None),
        Some(ScheduleHold::OtherRun(name)) => (None, None, Some(name)),
    };
    let existing = schedule
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    let generation = schedule.metadata.generation.unwrap_or(0);
    let (reason, message) = if schedule.spec.schedule.suspend {
        ("Suspended", "the schedule is suspended")
    } else {
        ("Scheduled", "the schedule is reconciled and active")
    };
    let conditions = io::set_ready(
        &existing,
        Some(generation),
        io::ReadyOutcome::Ready,
        reason,
        message,
    );
    // Upsert the timezone-ambiguity condition either way so it clears once the
    // disagreement is resolved (order-stable, transition-time-preserving).
    let tz_message = match ambiguity {
        Some(a) => format!(
            "matched repositories disagree on scheduleDefaults.timezone ({}); using UTC. \
             Fix: set spec.schedule.timezone.",
            a.candidates.join(", ")
        ),
        None => "schedule timezone resolved without ambiguity".to_string(),
    };
    let conditions = io::upsert_condition(
        &conditions,
        SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION,
        ambiguity.is_some(),
        if ambiguity.is_some() {
            SCHEDULE_TIMEZONE_AMBIGUOUS_REASON
        } else {
            SCHEDULE_TIMEZONE_RESOLVED_REASON
        },
        &tz_message,
        Some(generation),
    );
    // Upsert the runnable gate either way, so it CLEARS the moment the schedule
    // can fire again (the blocking Snapshot was deleted, or this build learned
    // the phase). A registered structural gate that could only ever be set would
    // be worse than none — doctor would report a resolved outage forever.
    let (runnable_reason, runnable_message) = match blocked {
        Some(b) => (
            BLOCKED_ON_UNREADABLE_RUN_REASON,
            format!(
                "no more backups will run: Snapshot `{}` is at phase `{}`, which this kopiur \
                 version does not recognize (probably written by a newer one). Fix: finish the \
                 operator upgrade, or delete Snapshot `{}` if its run is over.",
                b.snapshot, b.phase, b.snapshot
            ),
        ),
        None => (
            "Runnable",
            "the schedule's concurrency gate is clear".to_string(),
        ),
    };
    let conditions = io::upsert_condition(
        &conditions,
        SCHEDULE_RUNNABLE_CONDITION,
        blocked.is_none(),
        runnable_reason,
        &runnable_message,
        Some(generation),
    );
    // The `Replace`-held-by-a-parked-run marker. Both polarities, same reason as
    // the runnable gate: it is the transition guard for the Normal event, so a
    // stale `True` would suppress the event forever once the pool drained and
    // re-saturated. NOT a structural gate — it needs no human and self-clears.
    let (parked_reason, parked_message) = match parked {
        Some(run) => (
            WAITING_FOR_REPOSITORY_SLOT_REASON,
            format!(
                "waiting: the run this slot would replace (`{run}`) is still queued for a \
                 mover slot, so replacing it would not help. This clears on its own."
            ),
        ),
        None => (
            REPLACEMENT_NOT_HELD_REASON,
            "no replacement is held behind the repository's concurrency cap".to_string(),
        ),
    };
    let conditions = io::upsert_condition(
        &conditions,
        SCHEDULE_REPLACEMENT_HELD_CONDITION,
        parked.is_some(),
        parked_reason,
        &parked_message,
        Some(generation),
    );
    // Held by a run this schedule did not start (#584). Both polarities, for the
    // same reason as the parked marker: it is the event's transition guard.
    let (other_reason, other_message) = match other {
        Some(run) => (
            kopiur_api::consts::OTHER_RUN_ACTIVE_REASON,
            other_run_message(&schedule.namespace().unwrap_or_default(), run),
        ),
        None => (
            kopiur_api::consts::NO_OTHER_RUN_ACTIVE_REASON,
            "no run outside this schedule is holding it".to_string(),
        ),
    };
    let conditions = io::upsert_condition(
        &conditions,
        kopiur_api::consts::SCHEDULE_HELD_BY_OTHER_RUN_CONDITION,
        other.is_some(),
        other_reason,
        &other_message,
        Some(generation),
    );
    // Fan-out cap condition (#368): asserted (both polarities, so a fixed
    // recipe self-clears) ONLY on fire passes — `None` on wait/hold passes
    // leaves the recorded value untouched, so the condition persists between
    // slots instead of flapping set→cleared each requeue.
    let conditions = match fanout_cap {
        None => conditions,
        Some([]) => io::upsert_condition(
            &conditions,
            SCHEDULE_FANOUT_CAPPED_CONDITION,
            false,
            FANOUT_WITHIN_CAP_REASON,
            "every fired slot's fan-out stayed within the cap",
            Some(generation),
        ),
        Some(skips) => {
            let detail: Vec<String> = skips
                .iter()
                .map(|sk| {
                    format!(
                        "policy `{}`: {} member(s) x {} repositorie(s) = {} children",
                        sk.policy,
                        sk.members,
                        sk.repos,
                        sk.members.saturating_mul(sk.repos)
                    )
                })
                .collect();
            io::upsert_condition(
                &conditions,
                SCHEDULE_FANOUT_CAPPED_CONDITION,
                true,
                FANOUT_TOO_LARGE_REASON,
                &format!(
                    "slot skipped for {}: members x repositories exceeds the limit of \
                     {FANOUT_CAP} Snapshots per slot, so no backups ran. Fix: narrow the \
                     pvcSelector or reduce spec.repositories.",
                    detail.join("; ")
                ),
                Some(generation),
            )
        }
    };
    (serde_json::json!(conditions), generation)
}

/// Why a DUE slot is being held shut this reconcile — the single input to the
/// two hold conditions [`schedule_ready_status`] writes. An enum rather than two
/// `Option`s because the states are mutually exclusive by construction
/// ([`replace_plan`] returns one plan) and an exhaustive match is what forces a
/// future hold to declare which condition surfaces it.
#[derive(Debug, Clone, Copy)]
enum ScheduleHold<'a> {
    /// A run at a phase this build cannot read — `ScheduleRunnable=False`, the
    /// registered structural gate. Needs a human; never self-clears.
    Unreadable(&'a UnreadableRun),
    /// `concurrencyPolicy: Replace` waiting on a run parked behind its
    /// repository's concurrency cap — `ReplacementHeld=True`. Self-clears.
    ParkedRun(&'a str),
    /// `Forbid`/`Replace` waiting on a `Running` run of the same policy that this
    /// schedule did not start (manual, another schedule, hand-written) —
    /// `HeldByOtherRun=True` (#584). Clears when that run finishes.
    OtherRun(&'a str),
}

/// The user-facing text for a slot held by another run: names the blocking
/// `Snapshot` (always in the schedule's namespace) and says it was not started by
/// this schedule. Only a `Running` foreign run holds a slot ([`slot_blockers`]).
fn other_run_message(namespace: &str, run: &str) -> String {
    format!(
        "Waiting for Snapshot {namespace}/{run} (a manual or other run of this policy) to finish."
    )
}

/// Whether `status.conditions` already records the held-by-another-run state —
/// the transition guard for its Normal event (see
/// [`recorded_held_by_parked_run`]).
fn recorded_held_by_other_run(schedule: &SnapshotSchedule) -> bool {
    schedule
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::SCHEDULE_HELD_BY_OTHER_RUN_CONDITION)
        .is_some_and(|c| c.status == "True")
}

/// Whether `status.conditions` already records the `Replace`-held-by-parked-run
/// state. The transition guard for its Normal Event, mirroring
/// [`recorded_blocked_on_unreadable`]: the held branch re-runs on every requeue
/// (at the 1s floor, since the slot is already due), so an Event per pass would
/// bury the namespace's event log within seconds.
fn recorded_held_by_parked_run(schedule: &SnapshotSchedule) -> bool {
    schedule
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::SCHEDULE_REPLACEMENT_HELD_CONDITION)
        .is_some_and(|c| c.status == "True")
}

/// What the not-due `Wait` path computed this pass that a status patch would
/// record. A struct so the boolean inputs of [`wait_needs_status_patch`] cannot
/// be swapped at the call site.
#[derive(Debug, Clone, Copy, Default)]
struct WaitFacts {
    /// The `TimezoneDefaultAmbiguous` state this pass resolved.
    tz_ambiguous: bool,
    /// Whether `Replace` is holding this slot behind a parked run.
    parked: bool,
    /// Whether a run this schedule did not start is holding this slot (#584).
    other_run: bool,
}

/// Whether `status.observedGeneration` lags `metadata.generation` — a spec edit
/// the status does not describe yet. An absent generation counts as `0`, matching
/// what [`schedule_ready_status`] writes, so this can never request a patch forever.
fn observed_generation_stale(schedule: &SnapshotSchedule) -> bool {
    let generation = schedule.metadata.generation.unwrap_or(0);
    schedule.status.as_ref().and_then(|s| s.observed_generation) != Some(generation)
}

/// **Pure.** Whether the not-due `Wait` path must write status this pass. Steady
/// state is patch-free; a patch is needed when a recorded condition no longer
/// matches this pass (`now`), when an unreadable-run gate must clear, or when
/// `observedGeneration` lags a spec edit (#545).
///
/// Exhaustive over the resolution: a `Degraded` pass writes nothing, because it
/// asserts nothing about ambiguity. It does not catch the generation up either —
/// the next resolved pass does, so a stale generation lasts at most until then.
fn wait_needs_status_patch(
    schedule: &SnapshotSchedule,
    resolution: &ScheduleResolution,
    now: WaitFacts,
) -> bool {
    match resolution {
        ScheduleResolution::Degraded { .. } => false,
        ScheduleResolution::Resolved { .. } => {
            now.tz_ambiguous != recorded_tz_ambiguous(schedule)
                || recorded_blocked_on_unreadable(schedule)
                || now.parked != recorded_held_by_parked_run(schedule)
                || now.other_run != recorded_held_by_other_run(schedule)
                || observed_generation_stale(schedule)
        }
    }
}

/// Whether `status.conditions` already records the blocked-on-unreadable-run
/// gate. The transition guard for its Warning Event: this branch re-runs on
/// every hold requeue, and an Event per pass would bury the cluster's event log.
fn recorded_blocked_on_unreadable(schedule: &SnapshotSchedule) -> bool {
    schedule
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|c| c.type_ == crate::consts::SCHEDULE_RUNNABLE_CONDITION)
        .is_some_and(|c| {
            c.status == "False" && c.reason == crate::consts::BLOCKED_ON_UNREADABLE_RUN_REASON
        })
}

/// Reconcile a `SnapshotSchedule`.
#[tracing::instrument(skip(schedule, ctx), fields(kind = "SnapshotSchedule", namespace = %schedule.namespace().unwrap_or_default(), name = %schedule.name_any()))]
pub async fn reconcile(schedule: Arc<SnapshotSchedule>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the SnapshotSchedule reflector synced (the
    // applier gates on `store.wait_until_ready()`), so the breaker's owner lookup
    // (`schedule_owner_lookup`) can trust the store. See `Context::mark_schedule_synced`.
    ctx.mark_schedule_synced();
    let start = std::time::Instant::now();
    let result = reconcile_inner(&schedule, &ctx).await;
    ctx.metrics
        .record_reconcile("SnapshotSchedule", start.elapsed().as_secs_f64());
    result
}

async fn reconcile_inner(schedule: &SnapshotSchedule, ctx: &Context) -> Result<Action> {
    // Defensive re-validation (one validator, two callers — SKILL hard-rule 4).
    let errs = validate::validate_backup_schedule(&schedule.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let namespace = schedule
        .namespace()
        .ok_or_else(|| Error::Invariant("SnapshotSchedule has no namespace".into()))?;
    let sched_name = schedule.name_any();
    let api: Api<SnapshotSchedule> = Api::namespaced(ctx.client.clone(), &namespace);

    // ONE `SCHEDULE_LABEL` population per reconcile (#382 M1): the same slice
    // serves the failed-history prune, the `onScheduleDelete` propagation, and
    // the concurrency gate further down — these were three byte-identical LISTs.
    // Prune and propagation stay best-effort (a transient list/delete error must
    // NOT block firing the due backup; the next reconcile retries), but the
    // concurrency gate below keeps failing CLOSED: when this list errored, the
    // gate read propagates that error exactly as its own list did before.
    let snap_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &namespace);
    let children = schedule_children(ctx, &namespace, &sched_name).await;
    match &children {
        Ok(items) => {
            // Bound failure history: prune this schedule's oldest `Failed`
            // Snapshots beyond `failedJobsHistoryLimit` (GFS retention only
            // prunes successes), so a persistently-failing precondition or
            // backend can't accumulate `Failed` CRs without limit.
            if let Err(e) = prune_failed_history(
                &snap_api,
                &sched_name,
                items,
                schedule.spec.failed_jobs_history_limit,
            )
            .await
            {
                tracing::warn!(schedule = %sched_name, error = %e, "failed-history prune errored; continuing to schedule");
            }
            // Propagate a `spec.deletion.onScheduleDelete` edit to existing
            // produced children whose stamped cascade value has drifted (so an
            // edit to Delete actually cascades already-created Snapshots, not
            // just future ones).
            let desired_cascade = kopiur_api::snapshot_schedule::effective_on_schedule_delete(
                schedule.spec.deletion.as_ref(),
            );
            if let Err(e) =
                propagate_cascade_stamp(&snap_api, &sched_name, items, desired_cascade).await
            {
                tracing::warn!(schedule = %sched_name, error = %e, "onScheduleDelete propagation errored; continuing to schedule");
            }
        }
        Err(e) => {
            tracing::warn!(schedule = %sched_name, error = %e, "could not list Snapshots; skipped failed-history prune and onScheduleDelete this pass");
        }
    }

    let seed = schedule.uid().unwrap_or_else(|| schedule.name_any());
    let now = Utc::now();
    // Effective cron TIMING resolution for this reconcile — timezone AND jitter
    // window. When the schedule sets its own `spec.schedule.{timezone,jitter}`, each
    // wins with no lookups for that half. Otherwise the half is inherited from the
    // target policies' repository `scheduleDefaults` (timezone: agree-or-UTC, a
    // disagreement among selector matches degrades to UTC + a status condition;
    // jitter: agree-or-none, a disagreement warn-logs and applies no jitter). A
    // referent GET/list failure (or a missing policy/repo) yields `Degraded` — which
    // must NOT invalidate an established pin (a transient apiserver blip would
    // otherwise flap the pinned slot to UTC/no-jitter timing and back); it only
    // self-heals a first pin. See `resolve_pinned_slot` / `first_pin`.
    let resolution = resolve_effective_schedule(ctx, schedule, &namespace).await;

    // The previously-pinned slot (status.nextSchedule) is the one that may now be
    // due. If absent (first reconcile), compute the upcoming slot from now and
    // pin it without firing (GitOps-friendly: runOnCreate defaults false).
    let pinned = schedule
        .status
        .as_ref()
        .and_then(|s| s.next_schedule.as_ref());
    let pinned_slot = pinned
        .and_then(|r| r.at.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    // The timezone and jitter window this slot was pinned with. Absent on legacy pins
    // (written before the respective field existed) → treated as "unchanged" so an
    // upgrade never churns the pin.
    let pinned_tz = pinned.and_then(|r| r.timezone.clone());
    let pinned_jitter = pinned.and_then(|r| r.jitter.clone());
    let pinned_cron = pinned.and_then(|r| r.cron.clone());

    if let Some(slot) = pinned_slot {
        // Effective zone/window + whether the pin is stale, honoring Degraded
        // semantics: `Resolved` invalidates iff a recorded value actually changed;
        // `Degraded` keeps the pin's own zone AND window and never invalidates (no
        // flap on a referent blip).
        let recorded = PinnedSlot {
            timezone: pinned_tz.as_deref(),
            jitter: pinned_jitter.as_deref(),
            cron: pinned_cron.as_deref(),
        };
        let (eff, needs_recompute) =
            resolve_pinned_slot(&schedule.spec.schedule.cron, recorded, &resolution);
        let (tz, tz_ambiguity) = (eff.tz, eff.ambiguity.clone());
        let jitter_window = eff.window();
        // If an effective timing input changed since this slot was pinned (a
        // `spec.schedule.{cron,timezone,jitter}` edit or a repo `scheduleDefaults` change),
        // the pinned wall-clock instant is stale. Recompute deterministically via the
        // existing `next_fire` (croner + deterministic jitter — NO new randomness)
        // and re-pin with the new inputs without firing; the requeue re-enters and the
        // freshly-pinned slot fires when due. The equal case falls through untouched.
        if needs_recompute {
            let next = next_fire(&schedule.spec.schedule.cron, jitter_window, &seed, now, tz)?;
            // Re-pinning for a timezone change CLEARS the runnable gate, and that
            // is correct rather than merely convenient: this path abandons the
            // stale slot and pins a fresh one in the future, so at this instant
            // there is no due slot for anything to hold shut. If the blocker is
            // still there when the new slot comes due, the concurrency path below
            // re-sets the gate (and re-Events) then.
            let (conditions, generation) =
                schedule_ready_status(schedule, tz_ambiguity.as_ref(), None, None);
            io::patch_status(
                &api,
                &sched_name,
                serde_json::json!({
                    "nextSchedule": eff.pin_json(next),
                    "observedGeneration": generation,
                    "conditions": conditions,
                }),
            )
            .await?;
            tracing::info!(
                schedule = %sched_name,
                from_timezone = ?pinned_tz, to_timezone = %tz.name(),
                from_jitter = ?pinned_jitter, to_jitter = ?eff.jitter,
                from_cron = ?pinned_cron, to_cron = %eff.cron,
                "schedule cron, timezone or jitter changed; recomputed the next slot"
            );
            let until = (next - now).to_std().unwrap_or(StdDuration::from_secs(60));
            return Ok(Action::requeue(until.max(StdDuration::from_secs(1))));
        }
        // Is a run currently active (an unfinished Snapshot owned by this
        // schedule)? Classified from the children slice fetched once above; a
        // list failure fails CLOSED here (propagates), never "no active runs".
        let items = match children {
            Ok(items) => items,
            Err(e) => return Err(e),
        };
        let runs = classify_active_runs(&items);
        let disposition = slot_disposition(&schedule.spec.schedule, slot, now, runs.active);
        // #584: `Forbid` and `Replace` must also see runs this schedule did not
        // start — a manual `snapshot now`, another schedule, a hand-written CR —
        // for the same target policy. Only read when the slot is about to fire
        // (the store read is in-process; a cold store falls back to a live LIST,
        // and a read error fails CLOSED by propagating, never "nothing running").
        // A foreign run downgrades the Fire to a Wait BEFORE the `Replace` plan
        // below is computed, so `Replace` deletes nothing: it never cancels a run
        // it does not own, and holding the whole slot (its own prior run included)
        // until the foreign run finishes is the safe answer.
        let other_run =
            if needs_other_run_check(schedule.spec.schedule.concurrency_policy, disposition) {
                let targets = target_policy_refs(ctx, schedule, &namespace).await?;
                let rows = io::namespace_snapshots(ctx, &namespace).await?;
                first_foreign_run(&slot_blockers(&rows, &items, &namespace, &targets))
            } else {
                None
            };
        let disposition = match other_run {
            Some(_) => SlotDisposition::Wait,
            None => disposition,
        };
        // `concurrencyPolicy: Replace` — what to do with the runs this slot is
        // about to replace, decided from the SAME children slice (no extra
        // LIST). Computed BEFORE the blocker filter below because two of its
        // outcomes must convert this Fire into a Wait: `BlockedUnreadable`
        // (fail closed — never delete an unclassifiable run) folds into the
        // very same `ScheduleRunnable` gate `Forbid` uses, and
        // `HeldByParkedRun` holds the slot while the repository's mover-Job
        // concurrency pool is saturated. Exhaustive over the policy so a new
        // variant must state its replacement semantics before this compiles.
        let replace = match schedule.spec.schedule.concurrency_policy {
            ConcurrencyPolicy::Forbid | ConcurrencyPolicy::Allow => None,
            ConcurrencyPolicy::Replace => (disposition == SlotDisposition::Fire && runs.active)
                .then(|| replace_plan(&items, slot)),
        };
        // The two refuse-to-fire plans downgrade the disposition, so the
        // pin is kept and the requeue re-enters (exactly the `Wait` contract).
        let (disposition, parked_hold) = match &replace {
            None | Some(ReplacePlan::Clear | ReplacePlan::Delete(_)) => (disposition, None),
            Some(ReplacePlan::BlockedUnreadable(_)) => (SlotDisposition::Wait, None),
            Some(ReplacePlan::HeldByParkedRun(name)) => {
                (SlotDisposition::Wait, Some(name.as_str()))
            }
        };
        // The blocker only MATTERS when it is actually holding a due slot shut:
        // under `concurrencyPolicy: Allow` an unreadable run does not block, and
        // a suspended or not-yet-due schedule is not being held by anything.
        // Computed once here so every status write below either sets or CLEARS
        // the `ScheduleRunnable` gate from the same fact.
        let blocker = runs.unreadable.as_ref().filter(|_| {
            disposition == SlotDisposition::Wait
                && !schedule.spec.schedule.suspend
                && should_fire_now(slot, now)
        });
        // The ONE hold fact every status write below asserts (or clears). The
        // unreadable gate wins when both could apply — `replace_plan` already
        // gives it precedence, so this only re-states that ordering.
        let hold = match (blocker, parked_hold, other_run.as_deref()) {
            (Some(b), _, _) => Some(ScheduleHold::Unreadable(b)),
            (None, Some(p), _) => Some(ScheduleHold::ParkedRun(p)),
            (None, None, Some(o)) => Some(ScheduleHold::OtherRun(o)),
            (None, None, None) => None,
        };
        // A slot expired past `startingDeadlineSeconds` must re-pin forward, or the
        // wait branch below computes `(slot - now)` for a past instant and requeues
        // at the 1s floor forever with the pin stuck on the expired slot. Skip it
        // (CronJob missed-slot semantics), record the skip as a Normal event, and
        // pin the next upcoming slot.
        if disposition == SlotDisposition::SkipExpired {
            let next = next_fire(&schedule.spec.schedule.cron, jitter_window, &seed, now, tz)?;
            let (conditions, generation) =
                schedule_ready_status(schedule, tz_ambiguity.as_ref(), hold, None);
            io::patch_status(
                &api,
                &sched_name,
                serde_json::json!({
                    "nextSchedule": eff.pin_json(next),
                    "observedGeneration": generation,
                    "conditions": conditions,
                }),
            )
            .await?;
            io::publish_normal_event(
                ctx,
                schedule,
                "MissedSchedule",
                "SkipExpiredSlot",
                &format!(
                    "skipped slot {}: missed startingDeadlineSeconds ({}s); next run at {}",
                    slot.to_rfc3339(),
                    schedule
                        .spec
                        .schedule
                        .starting_deadline_seconds
                        .unwrap_or(0),
                    next.to_rfc3339(),
                ),
            )
            .await;
            tracing::info!(
                schedule = %sched_name, slot = %slot.to_rfc3339(), next = %next.to_rfc3339(),
                "skipped an expired slot (startingDeadlineSeconds); re-pinned forward"
            );
            let until = (next - now).to_std().unwrap_or(StdDuration::from_secs(60));
            return Ok(Action::requeue(until.max(StdDuration::from_secs(1))));
        }
        if disposition == SlotDisposition::Fire {
            // `concurrencyPolicy: Replace`: cancel the runs this slot replaces
            // BEFORE minting, so the old mover is stopped rather than left
            // racing the new one. Exhaustive — the two hold variants are
            // unreachable here (they downgraded the disposition to `Wait`
            // above), but they are STATED rather than swept into a catch-all so
            // a future plan variant must decide its fire-time behavior.
            match &replace {
                None | Some(ReplacePlan::Clear) => {}
                Some(ReplacePlan::Delete(victims)) => {
                    replace_active_runs(ctx, schedule, &namespace, &snap_api, victims).await?;
                }
                Some(ReplacePlan::BlockedUnreadable(_) | ReplacePlan::HeldByParkedRun(_)) => {}
            }
            // Fire one Snapshot per resolved policy (single policyRef, or each
            // policySelector match — ADR-0005 §10). The single-ref form keeps the
            // slot-stamped name for lastSchedule.snapshotRef.
            let outcome = fire_for_targets(ctx, schedule, &namespace, slot).await?;
            let snapshot_ref = schedule
                .spec
                .policy_ref
                .as_ref()
                .filter(|_| !outcome.fanned_out)
                .map(|_| scheduled_backup_name(&sched_name, slot));
            let next = next_fire(&schedule.spec.schedule.cron, jitter_window, &seed, now, tz)?;
            let (conditions, generation) = schedule_ready_status(
                schedule,
                tz_ambiguity.as_ref(),
                hold,
                Some(&outcome.cap_skipped),
            );
            io::patch_status(
                &api,
                &sched_name,
                serde_json::json!({
                    "lastSchedule": { "at": slot.to_rfc3339(), "snapshotRef": snapshot_ref.map(|n| serde_json::json!({ "name": n })) },
                    "nextSchedule": eff.pin_json(next),
                    "consecutiveFailures": 0,
                    "observedGeneration": generation,
                    "conditions": conditions,
                }),
            )
            .await?;
            let until = (next - now).to_std().unwrap_or(StdDuration::from_secs(60));
            return Ok(Action::requeue(until.max(StdDuration::from_secs(1))));
        }
        // A DUE slot held shut by a run this build cannot read. Unlike every other
        // `Wait`, this one never resolves on its own: `classify_active_runs` fails
        // closed on an unreadable phase (correctly — it may be a live run), but this
        // build can never see that phase become terminal, so under the default
        // `concurrencyPolicy: Forbid` the schedule stops firing PERMANENTLY while
        // every object involved still looks healthy. That is #359's shape one kind
        // removed, so it is surfaced on the SnapshotSchedule itself: a registered
        // structural gate (`ScheduleRunnable=False`) plus a one-shot Warning Event.
        if let Some(blocked) = blocker {
            let (conditions, generation) = schedule_ready_status(
                schedule,
                tz_ambiguity.as_ref(),
                Some(ScheduleHold::Unreadable(blocked)),
                None,
            );
            io::patch_status(
                &api,
                &sched_name,
                serde_json::json!({
                    "observedGeneration": generation,
                    "conditions": conditions,
                }),
            )
            .await?;
            // Transition-guarded: this branch re-runs on every hold requeue, and
            // one Event per pass would bury the namespace's event log.
            if !recorded_blocked_on_unreadable(schedule) {
                io::publish_warning_event(
                    ctx,
                    schedule,
                    crate::consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
                    "FinishOperatorUpgrade",
                    &format!(
                        "no more backups will run: Snapshot `{}` is at phase `{}`, which this \
                         kopiur version does not recognize. Fix: finish the operator upgrade, \
                         or delete that Snapshot if its run is over.",
                        blocked.snapshot, blocked.phase
                    ),
                )
                .await;
            }
            tracing::warn!(
                namespace = %namespace,
                schedule = %sched_name,
                blocking_snapshot = %blocked.snapshot,
                phase = %blocked.phase,
                "schedule blocked by a run at an unrecognized phase"
            );
            return Ok(Action::requeue(UNREADABLE_RUN_HOLD_REQUEUE));
        }

        // Slot not yet due: wait until it is. The ambiguity condition is otherwise
        // only rewritten on a status-patching path, so a resolved (or newly-arisen)
        // ambiguity could linger until the next fire. When resolution succeeded and
        // the freshly-computed state differs from what's recorded, patch just the
        // conditions; the equality guard keeps steady state patch-free, and a Degraded
        // pass is skipped entirely (it asserts nothing about ambiguity).
        // The runnable gate rides along for the same reason: `blocker` is `None`
        // here, so a schedule that was blocked and is now free clears the gate on
        // the first pass after the blocking Snapshot goes away. The
        // `ReplacementHeld` marker rides along too, in BOTH directions, so
        // entering the hold records it (arming the event's transition guard) and
        // the pool draining clears it.
        //
        // Note this Degraded skip is now reachable for a schedule that sets its own
        // `spec.schedule.timezone`, because resolving the INHERITED jitter half still
        // needs the referent reads. That widens an existing behavior class rather
        // than adding one — the skip already applied to every inheriting schedule —
        // and it is self-correcting: these conditions are re-evaluated on the next
        // successful pass (the pin's own requeue, or the referent watch firing when
        // the policy/repository returns), so a stale `TimezoneDefaultAmbiguous` or
        // `ScheduleRunnable` lingers at most until then and never past the next fire.
        //
        // A stale `observedGeneration` also forces the patch (#545): every spec
        // edit (a `suspend` toggle, a cron edit) bumps `metadata.generation`, and
        // without this the status — and Ready's reason — would keep describing the
        // old spec until the next fire.
        let held_recorded = recorded_held_by_parked_run(schedule);
        let other_recorded = recorded_held_by_other_run(schedule);
        let wait_now = WaitFacts {
            tz_ambiguous: tz_ambiguity.is_some(),
            parked: parked_hold.is_some(),
            other_run: other_run.is_some(),
        };
        // The hold events below are gated on THIS write: an event fires only on the
        // pass that records its condition. A `Degraded` pass writes nothing, so it
        // must emit nothing either — otherwise the unrecorded condition never arms
        // the transition guard and the event repeats on every requeue (15s for the
        // other-run hold, 1s for the parked one) for as long as resolution fails.
        let status_written = wait_needs_status_patch(schedule, &resolution, wait_now);
        if status_written {
            let (conditions, generation) =
                schedule_ready_status(schedule, tz_ambiguity.as_ref(), hold, None);
            io::patch_status(
                &api,
                &sched_name,
                serde_json::json!({
                    "observedGeneration": generation,
                    "conditions": conditions,
                }),
            )
            .await?;
        }
        // `Replace` is declining to fire a DUE slot. That is benign and
        // self-clearing (unlike the unreadable hold above), so it is a Normal
        // event rather than a Warning + structural gate — but it must not be
        // INVISIBLE: a schedule that silently stops firing is the #359 shape,
        // and a debug log alone leaves an operator watching `kubectl get
        // snapshots` with no explanation. Transition-gated on the condition just
        // written, so it fires once on entering the hold, not once per 1s requeue.
        if let Some(parked) = parked_hold {
            if status_written && !held_recorded {
                io::publish_normal_event(
                    ctx,
                    schedule,
                    kopiur_api::consts::WAITING_FOR_REPOSITORY_SLOT_REASON,
                    "AwaitRepositorySlot",
                    &format!(
                        "waiting: the run this slot would replace (`{parked}`) is still queued \
                         for a mover slot. Backups resume on their own; if this persists, raise \
                         the repository's mover concurrency."
                    ),
                )
                .await;
            }
            tracing::debug!(
                namespace = %namespace, schedule = %sched_name, parked_run = %parked,
                "concurrencyPolicy: Replace is holding this slot behind the repository's \
                 mover-Job concurrency cap"
            );
        }
        // Held by a running run this schedule did not start (#584). Normal, not
        // Warning: it clears when that run finishes. Transition-gated on the
        // condition just written, like the parked hold above, so it fires once on
        // entering the hold.
        if let Some(other) = other_run.as_deref() {
            if status_written && !other_recorded {
                io::publish_normal_event(
                    ctx,
                    schedule,
                    kopiur_api::consts::OTHER_RUN_ACTIVE_REASON,
                    "AwaitOtherRun",
                    &other_run_message(&namespace, other),
                )
                .await;
            }
            tracing::debug!(
                namespace = %namespace, schedule = %sched_name, other_run = %other,
                "holding a due slot behind a run of the same policy this schedule did not start"
            );
            return Ok(Action::requeue(OTHER_RUN_HOLD_REQUEUE));
        }
        let until = (slot - now).to_std().unwrap_or(StdDuration::from_secs(1));
        return Ok(Action::requeue(until.max(StdDuration::from_secs(1))));
    }

    // First reconcile (nextSchedule not yet pinned). Choose the timing inputs to pin:
    // the resolved zone/window, or UTC with no jitter when Degraded (self-heals —
    // once referents recover, the pinned-slot branch recomputes into the inherited
    // zone/window exactly once).
    let eff = first_pin(&schedule.spec.schedule.cron, &resolution);
    let (tz, tz_ambiguity) = (eff.tz, eff.ambiguity.clone());
    let next = next_fire(&schedule.spec.schedule.cron, eff.window(), &seed, now, tz)?;

    // Honor `runOnCreate`: fire one backup immediately instead of waiting for the
    // first cron slot. The run is anchored to the schedule's creation time (not
    // `now`) so its deterministic name is stable across retries — if the status
    // patch below fails and we re-enter this branch, the server-side apply
    // converges on the same Snapshot rather than creating a duplicate.
    let already_ran = schedule
        .status
        .as_ref()
        .and_then(|s| s.last_schedule.as_ref())
        .is_some();
    if should_run_on_create(&schedule.spec.schedule, already_ran) {
        // #584: the creation run is a FIRE like any due slot, so `Forbid`/`Replace`
        // hold it behind a `Running` run of the same policy this schedule did not
        // start. Nothing is pinned while held, so this branch re-runs and the
        // creation run still fires once that run finishes. Same pure helpers as the
        // pinned path; a read error fails CLOSED by propagating.
        if needs_other_run_check(
            schedule.spec.schedule.concurrency_policy,
            SlotDisposition::Fire,
        ) {
            let own = children?;
            let targets = target_policy_refs(ctx, schedule, &namespace).await?;
            let rows = io::namespace_snapshots(ctx, &namespace).await?;
            if let Some(other) =
                first_foreign_run(&slot_blockers(&rows, &own, &namespace, &targets))
            {
                return hold_run_on_create(ctx, &api, schedule, &namespace, &other, &tz_ambiguity)
                    .await;
            }
        }
        // metadata.creationTimestamp is a k8s-openapi `Time` wrapping a jiff
        // `Timestamp`; convert via unix seconds to chrono (matches snapshot_policy).
        let anchor = schedule
            .creation_timestamp()
            .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
            .unwrap_or(now);
        let outcome = fire_for_targets(ctx, schedule, &namespace, anchor).await?;
        let snapshot_ref = schedule
            .spec
            .policy_ref
            .as_ref()
            .filter(|_| !outcome.fanned_out)
            .map(|_| scheduled_backup_name(&sched_name, anchor));
        // First reconcile: no prior run of this schedule exists, so no blocker.
        let (conditions, generation) = schedule_ready_status(
            schedule,
            tz_ambiguity.as_ref(),
            None,
            Some(&outcome.cap_skipped),
        );
        io::patch_status(
            &api,
            &sched_name,
            serde_json::json!({
                "lastSchedule": { "at": anchor.to_rfc3339(), "snapshotRef": snapshot_ref.map(|n| serde_json::json!({ "name": n })) },
                "nextSchedule": eff.pin_json(next),
                "consecutiveFailures": 0,
                "observedGeneration": generation,
                "conditions": conditions,
            }),
        )
        .await?;
        let until = (next - now).to_std().unwrap_or(StdDuration::from_secs(60));
        return Ok(Action::requeue(until.max(StdDuration::from_secs(1))));
    }

    // No runOnCreate: pin the next slot without firing (GitOps-friendly default).
    let (conditions, generation) =
        schedule_ready_status(schedule, tz_ambiguity.as_ref(), None, None);
    io::patch_status(
        &api,
        &sched_name,
        serde_json::json!({
            "nextSchedule": eff.pin_json(next),
            "observedGeneration": generation,
            "conditions": conditions,
        }),
    )
    .await?;
    let until = (next - now).to_std().unwrap_or(StdDuration::from_secs(60));
    Ok(Action::requeue(until.max(StdDuration::from_secs(1))))
}

/// Hold a `runOnCreate` first fire behind `other`, a `Running` run of the same
/// policy this schedule did not start (#584). Records `HeldByOtherRun=True` and
/// emits one Normal event on entering the hold. Nothing is pinned, so the next
/// pass re-enters the first-pin branch and fires the creation run once `other`
/// finishes. Transition-gated like the pinned path: while the hold is already
/// recorded and the generation is current, a pass writes and emits nothing.
async fn hold_run_on_create(
    ctx: &Context,
    api: &Api<SnapshotSchedule>,
    schedule: &SnapshotSchedule,
    namespace: &str,
    other: &str,
    tz_ambiguity: &Option<TimezoneAmbiguity>,
) -> Result<Action> {
    let recorded = recorded_held_by_other_run(schedule);
    let generation_stale = schedule.status.as_ref().and_then(|s| s.observed_generation)
        != schedule.metadata.generation;
    if !recorded || generation_stale {
        let (conditions, generation) = schedule_ready_status(
            schedule,
            tz_ambiguity.as_ref(),
            Some(ScheduleHold::OtherRun(other)),
            None,
        );
        io::patch_status(
            api,
            &schedule.name_any(),
            serde_json::json!({
                "observedGeneration": generation,
                "conditions": conditions,
            }),
        )
        .await?;
        if !recorded {
            io::publish_normal_event(
                ctx,
                schedule,
                kopiur_api::consts::OTHER_RUN_ACTIVE_REASON,
                "AwaitOtherRun",
                &other_run_message(namespace, other),
            )
            .await;
        }
    }
    tracing::debug!(
        namespace = %namespace, schedule = %schedule.name_any(), other_run = %other,
        "holding the runOnCreate fire behind a run of the same policy this schedule did not start"
    );
    Ok(Action::requeue(OTHER_RUN_HOLD_REQUEUE))
}

/// A deterministic, slot-stamped Snapshot name so the same slot is idempotent
/// across reconciles/replicas (`<schedule>-<YYYYmmddHHMMSS>`).
fn scheduled_backup_name(schedule: &str, slot: DateTime<Utc>) -> String {
    format!("{schedule}-{}", slot.format("%Y%m%d%H%M%S"))
}

/// A run of this schedule that holds the concurrency gate open on a phase string
/// THIS build cannot interpret — i.e. version skew, written by a newer kopiur.
///
/// Named separately from the plain "a run is active" bool because the two have
/// opposite futures: an ordinary active run reaches a terminal phase and
/// releases the gate, whereas this one never can under this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableRun {
    /// `metadata.name` of the blocking `Snapshot`.
    pub snapshot: String,
    /// Its `status.phase` verbatim, so the operator sees the actual string.
    pub phase: String,
}

/// The concurrency gate's answer: whether any unfinished run of this schedule
/// exists, plus — when the blocker is a phase this build cannot read — which one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActiveRuns {
    /// An unfinished `Snapshot` owned by this schedule exists.
    pub active: bool,
    /// The first blocker whose phase is `SnapshotPhase::Unknown`, if any.
    pub unreadable: Option<UnreadableRun>,
}

/// **Pure.** Classify this schedule's `Snapshot` children into [`ActiveRuns`].
/// Split from the `Api::list` so the concurrency gate — including the
/// version-skew blocker it must surface — is unit-tested without a cluster.
pub fn classify_active_runs(items: &[Snapshot]) -> ActiveRuns {
    use kopiur_api::SnapshotPhase;
    let mut out = ActiveRuns::default();
    for b in items {
        if b.metadata.deletion_timestamp.is_some() {
            continue;
        }
        // Exhaustive: "unfinished" is the complement of the terminal set here,
        // so a new phase must state which side of the schedule's concurrency
        // gate it falls on before it compiles.
        let unfinished = match b.status.as_ref().and_then(|s| s.phase.as_ref()) {
            None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
            Some(
                SnapshotPhase::Succeeded
                | SnapshotPhase::Failed
                | SnapshotPhase::Deleting
                | SnapshotPhase::Discovered
                | SnapshotPhase::Unchanged,
            ) => false,
            // Fail CLOSED: an unreadable phase may well be an in-flight run
            // written by a newer operator, and starting a second run for the
            // same schedule concurrently is the outcome this gate exists to
            // prevent. But failing closed here can never clear on its own — see
            // `unreadable` and the `ScheduleRunnable` gate that surfaces it.
            Some(SnapshotPhase::Unknown(raw)) => {
                if out.unreadable.is_none() {
                    out.unreadable = Some(UnreadableRun {
                        snapshot: b.name_any(),
                        phase: raw.clone(),
                    });
                }
                true
            }
        };
        out.active |= unfinished;
    }
    out
}

/// An unfinished, non-terminating `Snapshot` that bears on a due slot's
/// concurrency gate, by who started it (#584). An enum, not a bool, so every
/// consumer must say what it does with each kind — in particular that `Replace`
/// may only ever cancel an [`ActiveRun::Own`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveRun {
    /// One of this schedule's own children (the `schedule_children`
    /// population). Gated by [`classify_active_runs`] and, under `Replace`,
    /// cancellable by [`replace_plan`].
    Own(String),
    /// A run of one of this slot's target policies that this schedule did not
    /// start: a manual `snapshot now`, another schedule's child, a hand-written
    /// CR. Holds the slot under `Forbid` and `Replace`; never cancelled.
    Foreign(String),
}

/// **Pure.** Whether `snapshot`'s typed `spec.policyRef` names one of `targets`.
/// Both sides resolve an absent `namespace` to their own: the Snapshot's
/// namespace for its ref, the schedule's for a target. Deliberately the typed
/// spec reference, never the `CONFIG_LABEL` — labels are user-editable and are
/// not trusted to identify a recipe.
fn runs_target_policy(snapshot: &Snapshot, namespace: &str, targets: &[PolicyRef]) -> bool {
    let Some(pref) = snapshot.spec.policy_ref.as_ref() else {
        return false;
    };
    let snap_ns = snapshot.namespace();
    let pref_ns = pref
        .namespace
        .as_deref()
        .or(snap_ns.as_deref())
        .unwrap_or(namespace);
    targets
        .iter()
        .any(|t| t.name == pref.name && t.namespace.as_deref().unwrap_or(namespace) == pref_ns)
}

/// **Pure** (#584). Which `Snapshot`s in the schedule's namespace block a due
/// slot, classified [`ActiveRun::Own`] / [`ActiveRun::Foreign`] and sorted by
/// name so the reported blocker is deterministic. Non-terminating rows only; rows
/// outside `namespace` are ignored (the store is install-wide).
///
/// - **Own** children (`own`) block while unfinished — the concurrency gate's set
///   (`None` / `Pending` / `Running`), plus `Unknown` (fail closed, as in
///   [`classify_active_runs`]: a phase written by a newer operator may be a live
///   run of ours).
/// - **Foreign** runs of one of the slot's `targets` block only while `Running`,
///   i.e. actually moving data. A `None`/`Pending` foreign run may be stuck there
///   indefinitely (no privileged opt-in, missing repository) and must not silence
///   the schedule; an `Unknown` one is someone else's run and must not wedge us.
///   Failing open for a foreign run only risks the pre-#584 overlap, never data
///   loss.
pub fn slot_blockers(
    rows: &[Snapshot],
    own: &[Snapshot],
    namespace: &str,
    targets: &[PolicyRef],
) -> Vec<ActiveRun> {
    use kopiur_api::SnapshotPhase;
    let mut out: Vec<ActiveRun> = Vec::new();
    for row in rows {
        if row.namespace().as_deref() != Some(namespace)
            || row.metadata.deletion_timestamp.is_some()
        {
            continue;
        }
        let phase = row.status.as_ref().and_then(|s| s.phase.as_ref());
        let name = row.name_any();
        if own.iter().any(|o| o.name_any() == name) {
            let unfinished = match phase {
                None
                | Some(
                    SnapshotPhase::Pending | SnapshotPhase::Running | SnapshotPhase::Unknown(_),
                ) => true,
                Some(
                    SnapshotPhase::Succeeded
                    | SnapshotPhase::Failed
                    | SnapshotPhase::Deleting
                    | SnapshotPhase::Discovered
                    | SnapshotPhase::Unchanged,
                ) => false,
            };
            if unfinished {
                out.push(ActiveRun::Own(name));
            }
        } else if runs_target_policy(row, namespace, targets) {
            let moving_data = match phase {
                Some(SnapshotPhase::Running) => true,
                None
                | Some(
                    SnapshotPhase::Pending
                    | SnapshotPhase::Unknown(_)
                    | SnapshotPhase::Succeeded
                    | SnapshotPhase::Failed
                    | SnapshotPhase::Deleting
                    | SnapshotPhase::Discovered
                    | SnapshotPhase::Unchanged,
                ) => false,
            };
            if moving_data {
                out.push(ActiveRun::Foreign(name));
            }
        }
    }
    out.sort_by(|a, b| active_run_name(a).cmp(active_run_name(b)));
    out
}

/// The `Snapshot` name an [`ActiveRun`] carries, whoever started it.
fn active_run_name(run: &ActiveRun) -> &str {
    match run {
        ActiveRun::Own(name) | ActiveRun::Foreign(name) => name,
    }
}

/// **Pure** (#584). The first run in `blockers` this schedule did not start —
/// the one a held slot names. Own runs are skipped: they are gated by
/// [`classify_active_runs`] / [`replace_plan`], which already account for them.
pub fn first_foreign_run(blockers: &[ActiveRun]) -> Option<String> {
    blockers.iter().find_map(|run| match run {
        ActiveRun::Own(_) => None,
        ActiveRun::Foreign(name) => Some(name.clone()),
    })
}

/// **Pure** (#584). Whether this pass must look for runs this schedule did not
/// start. Only a slot that would otherwise FIRE needs the check, and only under
/// a policy that refuses to overlap runs. Exhaustive over the policy: `Allow`
/// runs beside anything, as before.
pub fn needs_other_run_check(policy: ConcurrencyPolicy, disposition: SlotDisposition) -> bool {
    match policy {
        ConcurrencyPolicy::Allow => false,
        ConcurrencyPolicy::Forbid | ConcurrencyPolicy::Replace => {
            disposition == SlotDisposition::Fire
        }
    }
}

/// What `concurrencyPolicy: Replace` must do with a due slot, given this
/// schedule's children. Four outcomes, because "cancel the old one" has two
/// distinct ways of being the wrong move — and both must stop the fire, not
/// just skip the deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacePlan {
    /// Nothing unfinished is in flight — fire normally, delete nothing.
    Clear,
    /// Delete exactly these children (sorted, so a fire is deterministic
    /// regardless of LIST/store order), then fire.
    Delete(Vec<String>),
    /// A child sits at a phase THIS build cannot read. Fail closed exactly like
    /// [`classify_active_runs`]: never delete what cannot be classified — the
    /// run may be live, written by a newer operator. Handled like `Forbid`'s
    /// hold (the `ScheduleRunnable=False` gate), so the operator sees the wedge
    /// instead of `Replace` silently destroying an in-flight newer-operator run.
    BlockedUnreadable(UnreadableRun),
    /// A child is parked behind its repository's mover-Job concurrency cap
    /// ([`kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `False`),
    /// carrying its name. Such a child is QUEUED, not running: deleting it
    /// would free nothing and the replacement would immediately park in the
    /// same queue — a delete-mint-park livelock that burns a CR per slot and
    /// never makes progress — while minting a sibling beside it is precisely
    /// the pileup the cap exists to prevent. So `Replace` degrades to
    /// `Forbid`-like behavior while the pool is saturated: no deletes, no fire,
    /// wait for the slot. Self-clears the moment the pool drains.
    HeldByParkedRun(String),
}

/// **Pure.** Whether `snapshot` was created strictly BEFORE `slot` — i.e. it
/// belongs to an earlier slot and is therefore a legitimate replacement victim.
/// A missing `creationTimestamp` answers `false` (fail closed: an undatable row
/// is never cancelled). See [`replace_plan`] for why this cut is exact.
fn created_before_slot(snapshot: &Snapshot, slot: DateTime<Utc>) -> bool {
    snapshot
        .creation_timestamp()
        .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
        .is_some_and(|created| created < slot)
}

/// **Pure.** Whether a `Snapshot` is parked behind its repository's mover-Job
/// concurrency cap — i.e. it holds
/// [`REPOSITORY_SLOT_AVAILABLE_CONDITION`](kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION)
/// at `False`. Callers scope this to the UNFINISHED, non-terminating children:
/// a long-finished run whose last recorded conditions still carry a stale
/// `False` must never hold a schedule shut forever.
fn parked_behind_slot(snapshot: &Snapshot) -> bool {
    snapshot
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .any(|c| {
            c.type_ == kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION
                && c.status == "False"
        })
}

/// **Pure.** Decide what `concurrencyPolicy: Replace` does with a due slot,
/// from this schedule's `Snapshot` children. Split from the IO so the whole
/// truth table — including both refuse-to-fire cases — is unit-tested without
/// a cluster, exactly like [`classify_active_runs`] beside it.
///
/// "Unfinished" is the SAME set the concurrency gate uses (`None` / `Pending` /
/// `Running`), matched exhaustively so a new phase must state which side of the
/// replacement it falls on before this compiles. Rows already terminating
/// (`deletionTimestamp` set) are skipped — they are on their way out and
/// re-deleting them is a no-op that would only pad the event.
///
/// **Precedence is fail-closed first.** An `Unknown` phase short-circuits to
/// [`ReplacePlan::BlockedUnreadable`] even when known-unfinished (or parked)
/// children are also present: the unreadable row is the one that needs a human,
/// and deleting its siblings while it is un-classifiable would be acting on a
/// half-understood picture. A parked child then wins over the delete set for
/// the livelock reason in [`ReplacePlan::HeldByParkedRun`].
///
/// ## `slot` is a data-safety filter, not a convenience
///
/// `Replace` must only ever cancel runs from a PREVIOUS slot. Without this
/// filter a **retried** fire silently eats its own output: if the first attempt
/// minted the child and then failed before the status patch landed (a mid
/// fan-out error, or a 409 on the status patch), the pin is still un-advanced,
/// so the retry re-enters with `disposition == Fire`, sees its own brand-new
/// `Pending` child as "an in-flight run", kills that child's mover Job, deletes
/// the CR — and then [`slot_fire_blocked_by_terminating`] skips the re-fire
/// because the slot twin is terminating. The eventual status patch still stamps
/// the slot as fired. Net effect: the slot is recorded as run and **no backup
/// exists**. Silent data loss, once per retried fire.
///
/// The cut is `creationTimestamp >= slot` and it is exact, not heuristic: a fire
/// re-pins `nextSchedule` via `next_fire(.., after = now, ..)`, which is always
/// strictly LATER than the `now` at which that fire minted its children (cron
/// occurrences are minute-granular and jitter only adds). So every child of an
/// earlier slot was created strictly before the currently-pinned `slot`
/// instant, and every child of THIS slot at or after it — including a
/// late-firing catch-up slot, whose successor pin is computed from `now`, not
/// from the slot.
///
/// A child with **no** `creationTimestamp` is skipped too (fail closed): an
/// undatable row cannot be proven to belong to a previous slot, and the cost of
/// being wrong is asymmetric — wrongly skipping degrades `Replace` to `Allow`
/// for one slot, wrongly deleting destroys a run.
pub fn replace_plan(items: &[Snapshot], slot: DateTime<Utc>) -> ReplacePlan {
    use kopiur_api::SnapshotPhase;
    let mut victims: Vec<String> = Vec::new();
    let mut parked: Option<String> = None;
    for b in items {
        if b.metadata.deletion_timestamp.is_some() {
            continue;
        }
        // Never cancel this slot's own output (see the doc above). Applied
        // BEFORE the phase match so a retry's own child cannot even raise the
        // unreadable/parked holds — it is not a "previous run" at all, and the
        // re-fire's server-side apply converges on it idempotently.
        if !created_before_slot(b, slot) {
            continue;
        }
        let unfinished = match b.status.as_ref().and_then(|s| s.phase.as_ref()) {
            None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
            Some(
                SnapshotPhase::Succeeded
                | SnapshotPhase::Failed
                | SnapshotPhase::Deleting
                | SnapshotPhase::Discovered
                | SnapshotPhase::Unchanged,
            ) => false,
            // Fail CLOSED, and louder than every other outcome: this build
            // cannot tell whether the run is live, so it must neither delete it
            // nor mint beside it. Reports the FIRST such child (matching
            // `classify_active_runs`) so the two gates name the same object.
            Some(SnapshotPhase::Unknown(raw)) => {
                return ReplacePlan::BlockedUnreadable(UnreadableRun {
                    snapshot: b.name_any(),
                    phase: raw.clone(),
                });
            }
        };
        if !unfinished {
            continue;
        }
        if parked.is_none() && parked_behind_slot(b) {
            parked = Some(b.name_any());
        }
        victims.push(b.name_any());
    }
    if let Some(name) = parked {
        return ReplacePlan::HeldByParkedRun(name);
    }
    if victims.is_empty() {
        return ReplacePlan::Clear;
    }
    victims.sort();
    ReplacePlan::Delete(victims)
}

/// **Pure.** Whether a victim read LIVE is still cancellable: it must exist, not
/// already be terminating, and still be unfinished (`None` / `Pending` /
/// `Running` — the same set [`replace_plan`] selects on, matched exhaustively so
/// a new phase must state its answer here too).
///
/// The phase re-check is the point. `replace_plan` runs against a possibly
/// store-derived slice, and a `Running` victim can commit its kopia snapshot and
/// flip to `Succeeded` in the window between that selection and this delete.
/// Existence-and-not-terminating alone would happily cancel it — deleting the CR
/// of a **completed** backup and leaving its kopia snapshot unreferenced. This
/// collapses that window to the sub-millisecond gap between this GET and the
/// delete below.
///
/// `Unknown` answers `false` for the usual reason: never destroy a run whose
/// phase this build cannot interpret.
fn still_replaceable(live: Option<&Snapshot>) -> bool {
    use kopiur_api::SnapshotPhase;
    let Some(row) = live else {
        return false;
    };
    if row.metadata.deletion_timestamp.is_some() {
        return false;
    }
    match row.status.as_ref().and_then(|s| s.phase.as_ref()) {
        None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
        Some(
            SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged
            | SnapshotPhase::Unknown(_),
        ) => false,
    }
}

/// Execute a [`ReplacePlan::Delete`]: cancel each victim run, then report the
/// names actually removed (a victim the live read says is gone, terminating, or
/// already finished is skipped and never appears in the Event).
///
/// Per victim, in this order:
///
/// 1. **Live-verify** (#382 C2): `children` may be reflector-store-derived —
///    trust the cache to SELECT, verify live before DESTROYING. A row that
///    vanished, started terminating, **or has since finished** is skipped, so a
///    stale store cannot re-delete an already-replaced run nor cancel a run that
///    completed after the snapshot was taken ([`still_replaceable`]).
/// 2. **Delete the mover Job first.** The Job carries the SAME name as its
///    `Snapshot` (see `snapshot::launch`'s `apply_mover_objects`). This is a
///    BACKGROUND delete (matching every other `delete_mover_run` caller), so the
///    pod is reaped asynchronously rather than synchronously — the guarantee is
///    ordering, not instantaneous death. What it buys is that the Job is
///    explicitly targeted *before* the CR goes away: deleting the CR first would
///    leave the mover's teardown entirely to ownerRef GC, and the `Snapshot`
///    finalizer releases immediately while `status.snapshot` is absent (the
///    normal mid-run state), so the CR can be fully gone with nothing having
///    asked the mover to stop.
/// 3. **Stamp then delete the CR** with [`PrunedBy::ReplacedRun`], so the
///    finalizer classifies this as an OPERATOR prune. A bare delete would
///    classify EXTERNAL and every `Replace` fire would push the repository's
///    mass-deletion breaker toward tripping.
///
/// Every step is 404-tolerant (a victim that vanished mid-loop is a no-op
/// success); a non-404 failure propagates so the reconcile retries WITHOUT
/// having minted the replacement.
///
/// Note what this does **not** reclaim: a killed mid-run mover may have left
/// partial upload data (and, if it checkpointed, an incomplete manifest) in the
/// repository. There is no committed kopia snapshot (`status.snapshot` is
/// unset), so the finalizer has nothing to delete; those blobs are reclaimed by
/// kopia's blob garbage collection during `Maintenance`, not here.
async fn replace_active_runs(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
    api: &Api<Snapshot>,
    victims: &[String],
) -> Result<Vec<String>> {
    let mut deleted: Vec<String> = Vec::new();
    for name in victims {
        let live = api.get_opt(name).await?;
        if !still_replaceable(live.as_ref()) {
            tracing::debug!(
                schedule = %schedule.name_any(), snapshot = %name,
                "skipping replacement victim: gone, terminating, or no longer in flight on live verify"
            );
            continue;
        }
        stop_replaced_mover(ctx, namespace, name, live.as_ref()).await?;
        io::annotate_then_delete_snapshot(api, name, PrunedBy::ReplacedRun).await?;
        tracing::info!(
            schedule = %schedule.name_any(), snapshot = %name,
            "cancelled an in-flight run (concurrencyPolicy: Replace)"
        );
        deleted.push(name.clone());
    }
    // ONE Event per fire listing every name — a per-victim Event would multiply
    // a fan-out schedule's slot into an event storm, and this is a single
    // transition (this slot replaced those runs), not N independent facts.
    if !deleted.is_empty() {
        io::publish_normal_event(
            ctx,
            schedule,
            "ReplacedActiveRun",
            "ReplaceInFlightRun",
            &format!(
                "cancelled {} running backup(s) to replace them (concurrencyPolicy: Replace): \
                 {}.",
                deleted.len(),
                deleted.join(", ")
            ),
        )
        .await;
    }
    Ok(deleted)
}

/// Stop the mover of a run being replaced, wherever that run put it.
///
/// A centrally executed run's Job is in the operator namespace, under the name
/// its status pinned. An in-namespace run's Job carries the Snapshot's own name;
/// in the operator namespace a Job of that name can instead be another
/// Snapshot's central Job, which is not this run's to stop.
async fn stop_replaced_mover(
    ctx: &Context,
    namespace: &str,
    name: &str,
    live: Option<&Snapshot>,
) -> Result<()> {
    let site = io::MoverSite::pinned(
        live.and_then(|s| s.status.as_ref())
            .and_then(|s| s.job.as_ref()),
        namespace,
        name,
    );
    match &site {
        io::MoverSite::InNamespace => {
            let theirs = io::is_another_runs_central_job(
                &ctx.client,
                ctx.operator_namespace.as_deref(),
                namespace,
                name,
            )
            .await?;
            if theirs {
                return Ok(());
            }
            io::delete_mover_run(&ctx.client, namespace, name).await
        }
        io::MoverSite::Central(central) => {
            let uid = live.and_then(|s| s.uid()).unwrap_or_default();
            io::delete_central_job(&ctx.client, central, &uid).await
        }
    }
}

/// This schedule's produced `Snapshot` children (the `SCHEDULE_LABEL`
/// population), fetched ONCE per reconcile and shared by the failed-history
/// prune, the `onScheduleDelete` propagation, and the concurrency gate (#382
/// M1 — these were previously three byte-identical LISTs per reconcile).
///
/// Served from the Snapshot reflector store when synced, live LIST otherwise
/// (#382 M3 via [`io::snapshot_children`] — namespace AND label filtered, C4).
/// The Forbid concurrency gate keeps failing CLOSED: a cold store falls
/// through to the live LIST, and a live-LIST error propagates to the gate
/// exactly as its own LIST error did before — an unavailable population is
/// never read as "no active runs".
async fn schedule_children(
    ctx: &Context,
    namespace: &str,
    schedule: &str,
) -> Result<Vec<Snapshot>> {
    io::snapshot_children(ctx, namespace, crate::consts::SCHEDULE_LABEL, schedule).await
}

/// A Snapshot's terminal time — the one ordering key for Failed-history pruning,
/// policy pruning and the consecutive-failures streak: `status.timing.endTime`
/// when present and parseable, else `metadata.creationTimestamp`. `None` only
/// when neither is usable.
pub(crate) fn snapshot_terminal_time(s: &Snapshot) -> Option<DateTime<Utc>> {
    s.status
        .as_ref()
        .and_then(|st| st.timing.as_ref())
        .and_then(|t| t.end_time.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .or_else(|| {
            s.creation_timestamp()
                .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
        })
}

/// **Pure.** Names of the `Failed` snapshots to delete so at most `limit` (the
/// newest, by terminal time) are retained PER REPOSITORY. Skips snapshots
/// already terminating. Mirrors `snapshot_policy::backups_to_delete` (GFS
/// retention) but for failures.
///
/// **Bucketing is by REPOSITORY ONLY** (the mint-time `spec.repository` pin's
/// [`repo_key`]; unpinned rows share one bucket), deliberately NOT by source:
/// single-repo and `pvcSelector` populations are all unpinned, so they land in
/// the one "" bucket — today's flat behavior byte-identical (bucketing by
/// source here would have 20×'d the retained failure rows for a 20-PVC
/// fan-out). What the repo dimension prevents is cross-repo eviction: with two
/// repositories, an outage of repo B fails every B child each slot, and a flat
/// bound would evict repo A's (rarer, still-diagnostic) failure records while
/// keeping only B's flood.
///
/// **Data-safety:** never prunes a `Failed` snapshot that owns a kopia snapshot
/// (`status.snapshot` set) — a backup can end `Failed` *after* its kopia snapshot
/// was created (e.g. an `afterSnapshot` hook aborts), and deleting that CR under the
/// default `Delete` policy would run `kopia snapshot delete` and destroy a real,
/// recoverable backup. Those CRs are kept; only artifact-less failures (preflight,
/// pre-snapshot errors) are history-bounded here.
pub(crate) fn failed_snapshots_to_prune(snapshots: &[Snapshot], limit: u32) -> Vec<String> {
    failed_rows_to_prune(snapshots.iter(), limit)
}

/// [`failed_snapshots_to_prune`] over any population of rows — the schedule's
/// own children, or (`snapshot_policy::manual_failed_snapshots_to_prune`) a
/// policy's failed manual runs. One selection rule, so the data-safety skips
/// below cannot drift between the two bounds.
pub(crate) fn failed_rows_to_prune<'a>(
    snapshots: impl Iterator<Item = &'a Snapshot>,
    limit: u32,
) -> Vec<String> {
    use kopiur_api::SnapshotPhase;
    let failed = snapshots.filter(|s| {
        let st = s.status.as_ref();
        // Exhaustive, not `== Failed`: this set's members get DELETED, so
        // every phase must say out loud whether it belongs in the
        // failure-history bound rather than inheriting an answer.
        let is_failed_history = st.and_then(|s| s.phase.as_ref()).is_some_and(|p| match p {
            SnapshotPhase::Failed => true,
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged => false,
            // Never delete a CR whose phase this build cannot read.
            SnapshotPhase::Unknown(_) => false,
        });
        is_failed_history
            && s.metadata.deletion_timestamp.is_none()
            // Never auto-delete a Failed snapshot that produced a kopia snapshot.
            && st.and_then(|s| s.snapshot.as_ref()).is_none()
    });
    let mut buckets: BTreeMap<String, Vec<&Snapshot>> = BTreeMap::new();
    for s in failed {
        let key = s
            .spec
            .repository
            .as_ref()
            .map(|r| repo_key(r, s.namespace().as_deref().unwrap_or_default()))
            .unwrap_or_default();
        buckets.entry(key).or_default().push(s);
    }
    buckets
        .into_values()
        .flat_map(|mut rows| {
            // Newest first; an unknown terminal time (`None`) sorts last
            // (treated as oldest) → pruned first.
            rows.sort_by_key(|s| std::cmp::Reverse(snapshot_terminal_time(s)));
            rows.into_iter()
                .skip(limit as usize)
                .filter_map(|s| s.metadata.name.clone())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Enforce `failedJobsHistoryLimit`: prune the schedule's oldest `Failed` Snapshots
/// beyond the limit. Consumes the shared per-reconcile children slice (#382 M1)
/// and the GFS-prune delete idiom (delete the CR → its finalizer +
/// `deletionPolicy` handle any kopia cleanup).
async fn prune_failed_history(
    api: &Api<Snapshot>,
    schedule: &str,
    children: &[Snapshot],
    limit: Option<u32>,
) -> Result<()> {
    let limit = kopiur_api::consts::effective_failed_jobs_history_limit(limit);
    for name in failed_snapshots_to_prune(children, limit) {
        // #382 C2: `children` may be store-derived — trust the cache to SELECT,
        // verify live before DESTROYING. A row that vanished or started
        // terminating since the reflector snapshot is skipped.
        if !io::confirm_row_live(api, &name).await? {
            continue;
        }
        // Stamp `pruned-by: failed-history` THEN delete, so the finalizer treats
        // this as an operator prune (bypassing the mass-deletion breaker), never
        // an external deletion. `failed_snapshots_to_prune` already excludes
        // terminating CRs, so there is no stamp-only partition here.
        io::annotate_then_delete_snapshot(api, &name, PrunedBy::FailedHistory).await?;
        tracing::info!(schedule = %schedule, snapshot = %name, "pruned Failed Snapshot (failedJobsHistoryLimit)");
    }
    Ok(())
}

/// Propagate a `spec.deletion.onScheduleDelete` edit to this schedule's existing
/// produced `Snapshot` children (labelled `SCHEDULE_LABEL`) whose stamped value
/// has drifted from `desired` ([`children_needing_cascade_stamp`]). One targeted
/// merge-patch per child under the controller field manager. Consumes the shared
/// per-reconcile children slice (#382 M1). Best-effort exactly like
/// [`prune_failed_history`]: a per-child error is logged and the reconcile
/// continues — propagation must never block firing the due backup.
async fn propagate_cascade_stamp(
    api: &Api<Snapshot>,
    schedule: &str,
    children: &[Snapshot],
    desired: ScheduleDeletePolicy,
) -> Result<()> {
    let value = serde_json::to_value(desired).unwrap_or(serde_json::Value::Null);
    for name in children_needing_cascade_stamp(children, desired) {
        let patch = serde_json::json!({ "spec": { "onScheduleDelete": value } });
        match api
            .patch(
                &name,
                &PatchParams::apply(io::FIELD_MANAGER),
                &Patch::Merge(&patch),
            )
            .await
        {
            Ok(_) => {
                tracing::info!(schedule = %schedule, snapshot = %name, ?desired, "propagated onScheduleDelete to child")
            }
            Err(kube::Error::Api(ae)) if ae.code == 404 => {}
            Err(e) => {
                tracing::warn!(schedule = %schedule, snapshot = %name, error = %e, "propagating onScheduleDelete to child failed; continuing")
            }
        }
    }
    Ok(())
}

/// The `Snapshot` at slot name `name` in `namespace`, for the
/// fire-into-a-terminating-object guard ([`slot_fire_blocked_by_terminating`]).
/// Prefers the shared `Snapshot` reflector store when it is populated AND synced
/// (no per-fire GET); falls back to a live `get_opt` when the store is unset or
/// not yet synced (a cold cache must never be read as "no twin").
async fn slot_twin(ctx: &Context, namespace: &str, name: &str) -> Result<Option<Arc<Snapshot>>> {
    use std::sync::atomic::Ordering;
    if let Some(store) = ctx.snapshot_store.get()
        && ctx.snapshot_synced.load(Ordering::Acquire)
    {
        return Ok(store.get(&ObjectRef::<Snapshot>::new(name).within(namespace)));
    }
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    Ok(api.get_opt(name).await?.map(Arc::new))
}

/// Resolve the set of `SnapshotPolicy` targets a fire should create a `Snapshot`
/// for (ADR-0005 §10). With `policyRef` it's the single named policy. With
/// `policySelector` it lists `SnapshotPolicy`s in the schedule's namespace and
/// returns each matching the selector (skipping suspended policies — §14(e)). The
/// XOR is webhook-enforced and re-validated in `reconcile_inner`; here a schedule
/// with neither yields an empty set (no fire).
async fn target_policy_refs(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
) -> Result<Vec<PolicyRef>> {
    if let Some(pref) = &schedule.spec.policy_ref {
        return Ok(vec![pref.clone()]);
    }
    let Some(selector) = &schedule.spec.policy_selector else {
        return Ok(Vec::new());
    };
    // Fan-out: read SnapshotPolicies in the schedule's namespace and filter by the
    // selector. (The schedule fires policies in its own namespace; a policyRef may
    // still cross namespaces, but the selector form is namespace-local by design.)
    // Prefer the shared SnapshotPolicy reflector store when published AND synced
    // (#382 M2) — this runs twice per reconcile (timezone default + fire loop),
    // so serving it in-process removes two LISTs. A cold store falls back to the
    // live LIST: an unset/unsynced store read as "no targets" would silently
    // skip firing (design rule R2 — live fallback, never deferral-as-empty).
    if let Some(store) = ctx.config_store.get()
        && io::read_from_store(
            true,
            ctx.config_synced.load(std::sync::atomic::Ordering::Acquire),
        )
    {
        let state = store.state();
        return Ok(select_policy_targets(
            state.iter().map(Arc::as_ref),
            namespace,
            selector,
        ));
    }
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), namespace);
    let policies = api.list(&ListParams::default()).await?.items;
    Ok(select_policy_targets(policies.iter(), namespace, selector))
}

/// **Pure.** The `policySelector` fan-out target set: every policy **in
/// `namespace`** matching `selector`, skipping suspended policies (§14(e)),
/// sorted by name (parity with the apiserver's name-ordered LIST, so the fire
/// loop's per-policy child naming is order-stable however the set was read).
///
/// The namespace filter is INSIDE this kernel deliberately (audit C4): the
/// reflector store is install-scope-wide, so an in-process replacement for a
/// namespaced label-selector LIST must filter namespace AND label — a
/// label-only filter would merge a matching policy from ANOTHER namespace into
/// this schedule's fan-out.
fn select_policy_targets<'a>(
    policies: impl IntoIterator<Item = &'a SnapshotPolicy>,
    namespace: &str,
    selector: &k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector,
) -> Vec<PolicyRef> {
    let mut refs: Vec<PolicyRef> = policies
        .into_iter()
        .filter(|p| {
            p.metadata.namespace.as_deref() == Some(namespace)
                && !p.spec.suspend
                && policy_matches_selector(
                    p.metadata.labels.as_ref().unwrap_or(&BTreeMap::new()),
                    selector,
                )
        })
        .map(|p| PolicyRef {
            name: p.name_any(),
            namespace: None,
        })
        .collect();
    refs.sort_by(|a, b| a.name.cmp(&b.name));
    refs
}

/// Resolve the effective cron timing inputs for this reconcile — the timezone (see
/// [`effective_timezone`]) AND the deterministic jitter window (see
/// [`resolve_schedule_jitter`]).
///
/// Each half is independent: `spec.schedule.timezone` / `spec.schedule.jitter` wins
/// for its own half with no inheritance. Lookups are skipped entirely only when BOTH
/// are set — an explicit timezone alone can't answer where the jitter window comes
/// from. Otherwise it GETs each target policy and resolves that policy's
/// repositories' `scheduleDefaults`, then applies agree-or-UTC to the timezones and
/// agree-or-no-jitter to the windows.
///
/// A jitter disagreement is warn-logged here rather than surfaced as a condition
/// (deliberately asymmetric with timezone): "no jitter" is a benign, correct
/// schedule, whereas the wrong timezone silently moves backups by hours.
///
/// Returns [`ScheduleResolution::Degraded`] on any referent GET/list failure (or a
/// missing policy/repo) rather than a genuinely-resolved UTC/no-jitter: a missing or
/// unreadable referent must not wedge scheduling, and — critically — must not be
/// mistaken for real values and used to invalidate an established pin (see
/// [`resolve_pinned_slot`]). The pin's own requeue plus the referent watch recover
/// once the referent returns.
///
/// Note an *empty* matched-policy set (a selector that matches nothing) is a genuine
/// `Resolved { tz: UTC, jitter: None }`, not `Degraded` — there was nothing to
/// inherit, and pinning that is correct.
async fn resolve_effective_schedule(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
) -> ScheduleResolution {
    let own_tz = schedule.spec.schedule.timezone.as_deref();
    let own_jitter = schedule.spec.schedule.jitter.as_deref();
    // Both halves set explicitly ⇒ nothing to inherit, so skip the referent lookup.
    if let (Some(tz), Some(jitter)) = (own_tz, own_jitter) {
        return ScheduleResolution::Resolved {
            tz: resolve_tz(Some(tz)),
            ambiguity: None,
            jitter: Some(jitter.to_string()),
        };
    }
    let Some(defaults) = matched_repo_schedule_defaults(ctx, schedule, namespace).await else {
        // Only the INHERITED halves are unknown: an explicitly-set timezone or
        // jitter needed no lookup, so it rides through the degrade rather than
        // collapsing to UTC / un-jittered.
        return ScheduleResolution::Degraded {
            own_tz: own_tz.map(|t| resolve_tz(Some(t))),
            own_jitter: own_jitter.map(str::to_string),
        };
    };
    let (tz, ambiguity) = inherited_timezone(own_tz, &defaults);
    // Exhaustive: a disagreement is a decision (apply no jitter AND tell the
    // operator), not the same fact as "everyone agreed on no jitter".
    let jitter = match inherited_jitter(own_jitter, &defaults) {
        ScheduleJitterResolution::Agreed(window) => window,
        ScheduleJitterResolution::Disagreed { candidates } => {
            tracing::warn!(
                schedule = %schedule.name_any(),
                namespace = %namespace,
                candidates = %candidates.join(", "),
                "matched repositories disagree on scheduleDefaults.jitter; using no jitter. \
                 Fix: set spec.schedule.jitter"
            );
            None
        }
    };
    ScheduleResolution::Resolved {
        tz,
        ambiguity,
        jitter,
    }
}

/// Gather one [`ScheduleDefaults`] per repository of every matched target policy
/// (the same target set the fire path uses — a single `policyRef`, or each
/// `policySelector` match). One entry PER REPOSITORY (#368): a multi-repo policy's
/// members feed the same agree-or-UTC / agree-or-no-jitter kernels as cross-policy
/// defaults do, so within-policy disagreement resolves identically.
///
/// `None` means the pass is **degraded** — a referent GET/list failed, or a matched
/// policy/repository was missing. The reason is logged here because the caller only
/// needs the yes/no: it maps `None` straight onto [`ScheduleResolution::Degraded`],
/// which preserves an established pin rather than mistaking a failure for a genuine
/// "UTC, no jitter" resolution.
async fn matched_repo_schedule_defaults(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
) -> Option<Vec<ScheduleDefaults>> {
    let policy_refs = match target_policy_refs(ctx, schedule, namespace).await {
        Ok(refs) => refs,
        Err(e) => {
            tracing::debug!(error = %e, "listing target policies for schedule defaults failed; degrading (established pin preserved)");
            return None;
        }
    };
    let mut defaults: Vec<ScheduleDefaults> = Vec::with_capacity(policy_refs.len());
    for pref in &policy_refs {
        match policy_repo_schedule_defaults(ctx, pref, namespace).await {
            Ok(per_repo) => defaults.extend(per_repo),
            Err(e) => {
                tracing::debug!(policy = %pref.name, error = %e, "resolving policy repository schedule defaults failed; degrading (established pin preserved)");
                return None;
            }
        }
    }
    Some(defaults)
}

/// **Pure.** Project the matched repositories' `scheduleDefaults` onto the timezone
/// half and run the agree-or-UTC kernel. An explicit `spec.schedule.timezone` (`own`)
/// wins outright and is never ambiguous — the lookups happened only because the
/// jitter half still needed them.
fn inherited_timezone(
    own: Option<&str>,
    defaults: &[ScheduleDefaults],
) -> (Tz, Option<TimezoneAmbiguity>) {
    if let Some(own) = own {
        return (resolve_tz(Some(own)), None);
    }
    let zones: Vec<Option<String>> = defaults.iter().map(|d| d.timezone.clone()).collect();
    effective_timezone(None, &zones)
}

/// **Pure.** The jitter half of [`inherited_timezone`]: project the matched
/// repositories' `scheduleDefaults` onto the jitter window and run the
/// agree-or-no-jitter kernel, preserving the disagreement signal for the caller's
/// warn (see [`ScheduleJitterResolution`]).
fn inherited_jitter(own: Option<&str>, defaults: &[ScheduleDefaults]) -> ScheduleJitterResolution {
    if let Some(own) = own {
        return ScheduleJitterResolution::Agreed(Some(own.to_string()));
    }
    let windows: Vec<Option<String>> = defaults.iter().map(|d| d.jitter.clone()).collect();
    resolve_schedule_jitter(None, &windows)
}

/// GET one target policy and return its repository/-ies' `scheduleDefaults`, one
/// entry PER REPOSITORY (#368 audit M9: a multi-repo policy contributes each
/// member's defaults, so the entries flow through the SAME agree-or-UTC + ambiguity
/// kernel ([`effective_timezone`]) — and the same agree-or-no-jitter kernel
/// ([`resolve_schedule_jitter`]) — as cross-policy defaults do; all members agree ⇒
/// that value; disagreement ⇒ UTC + the existing `TimezoneDefaultAmbiguous` warning
/// condition (timezone) or no jitter + a warn log (jitter), deterministically, with
/// no new admission machinery). The single-repo shape returns exactly one entry —
/// behavior unchanged. Honors `policyRef.namespace` for a cross-namespace ref; the
/// policy's repositories resolve in the policy's own namespace (matching how the
/// policy itself resolves them). A repository that sets no `scheduleDefaults` at all
/// contributes the empty default (every field `None`), which is exactly "sets no
/// default" for each half.
async fn policy_repo_schedule_defaults(
    ctx: &Context,
    policy_ref: &PolicyRef,
    schedule_ns: &str,
) -> Result<Vec<ScheduleDefaults>> {
    let policy_ns = policy_ref.namespace.as_deref().unwrap_or(schedule_ns);
    // Store-backed point reads (#382 M2): policy + repository both come from
    // the fetch kernel — a miss/cold store is live-confirmed, so the error
    // shapes (and the caller's Degraded handling) are unchanged.
    let policy = io::fetch_policy(ctx, policy_ns, &policy_ref.name)
        .await?
        .ok_or_else(|| {
            Error::MissingDependency(format!("SnapshotPolicy {policy_ns}/{}", policy_ref.name))
        })?;
    let mut defaults = Vec::new();
    for rref in kopiur_api::repository_refs(&policy.spec) {
        let repo = io::resolve_repository_ref_cached(ctx, rref, policy_ns).await?;
        defaults.push(repo.schedule_defaults.unwrap_or_default());
    }
    Ok(defaults)
}

/// Build the `SnapshotSpec` for a scheduled backup of `policy_ref`. Pure so the
/// `defaultDeletionPolicy` inheritance (issue #238) is unit-tested without a
/// cluster.
///
/// `default_deletion_policy` is the referenced `SnapshotPolicy`'s
/// `spec.defaultDeletionPolicy`. Threading it here — rather than always emitting
/// `deletion_policy: None` — is what makes the recipe-wide default actually reach
/// the produced `Snapshot`: the mutating admission webhook only fills in its
/// origin-aware `Delete` default when this field is `None`, so a never-resolved
/// policy default silently became `Delete` regardless of what the recipe asked
/// for. `None` here preserves that safe origin-aware default exactly.
/// `on_schedule_delete` is the schedule's EFFECTIVE cascade policy
/// (`effective_on_schedule_delete(spec.deletion.as_ref())`, absent → `Retain`),
/// stamped EXPLICITLY onto every produced `Snapshot` so the deletion finalizer's
/// cascade guard reads a concrete value rather than inferring one — a schedule
/// edited to `Delete` after a run propagates to existing children via
/// [`children_needing_cascade_stamp`].
fn scheduled_backup_spec(
    policy_ref: &PolicyRef,
    default_deletion_policy: Option<DeletionPolicy>,
    on_schedule_delete: ScheduleDeletePolicy,
    source: Option<kopiur_api::SnapshotSourceRef>,
    repository: Option<RepositoryRef>,
) -> SnapshotSpec {
    SnapshotSpec {
        // The mint-time repository pin: stamped (NORMALIZED, see `mint_cells`)
        // only for a MULTI-repository policy fan-out child (#368) — single-repo
        // children stay unpinned so their wire shape is byte-identical to
        // pre-feature CRs.
        repository,
        // Which PVC this child covers, for a `pvcSelector` expansion. `None`
        // for the ordinary single-source policy (#346).
        source,
        policy_ref: Some(policy_ref.clone()),
        tags: None,
        failure_policy: None,
        deletion_policy: default_deletion_policy,
        // Always explicit for produced Snapshots (the cascade guard's input).
        on_schedule_delete: Some(on_schedule_delete),
        pin: false,
        mover: None,
        // Scheduled backups never carry a templated description (out of
        // scope for M4 — description is per-invocation only).
        description: None,
    }
}

/// **Pure.** Names of a schedule's produced `Snapshot` children whose stamped
/// `spec.onScheduleDelete` must be re-stamped to `desired` (the schedule's
/// current effective cascade policy) after a `spec.deletion.onScheduleDelete`
/// edit. A child is selected iff it is NOT terminating AND its EFFECTIVE stamped
/// value differs from `desired`:
///
/// - stamped == `desired` → skip (already correct).
/// - stamped absent, `desired == Retain` → skip: an absent value already
///   resolves to `Retain` ([`effective_on_schedule_delete`]), so stamping it
///   would be pure status churn.
/// - stamped absent, `desired == Delete` → select: the child needs the explicit
///   `Delete` stamp so the cascade guard cascades.
/// - stamped differs (e.g. `Retain` vs. desired `Delete`) → select.
/// - terminating (deletionTimestamp set) → skip always: the child's finalizer is
///   already running on the value it captured; re-stamping it now is pointless
///   and races the delete.
pub fn children_needing_cascade_stamp(
    children: &[Snapshot],
    desired: ScheduleDeletePolicy,
) -> Vec<String> {
    children
        .iter()
        .filter(|c| c.metadata.deletion_timestamp.is_none())
        .filter(|c| {
            crate::snapshot::effective_on_schedule_delete(c.spec.on_schedule_delete) != desired
        })
        .filter_map(|c| c.metadata.name.clone())
        .collect()
}

/// **Pure.** Whether firing a slot must be SKIPPED because a `Snapshot` with the
/// target slot name already exists AND is terminating (`deletionTimestamp` set).
/// Re-firing would force-server-side-apply INTO that terminating object, silently
/// re-adopting/re-owning a CR whose finalizer is mid-cleanup
/// (fire-into-a-terminating-object). `None` (no such CR) ⇒ fire normally; the
/// next slot re-fires with a fresh name.
fn slot_fire_blocked_by_terminating(existing: Option<&Snapshot>) -> bool {
    existing.is_some_and(|s| s.metadata.deletion_timestamp.is_some())
}

/// **Pure.** Whether `policy` is safe to fire a scheduled `Snapshot` against —
/// it must not be mid-deletion. A `SnapshotPolicy` carrying a
/// `metadata.deletionTimestamp` is treated EXACTLY like an absent one by
/// [`policy_default_deletion_policy`]: firing into it would create a
/// `Snapshot` after the policy's own deletion-cascade finalizer
/// ([`crate::snapshot_policy::plan_policy_cascade`]) may already have LISTed
/// its children, stranding a child the cascade never accounts for.
fn policy_usable(policy: &SnapshotPolicy) -> bool {
    policy.metadata.deletion_timestamp.is_none()
}

/// GET the target policy and return its `spec.defaultDeletionPolicy` (issue #238).
/// Honors a cross-namespace `policyRef.namespace` exactly like
/// [`policy_repo_timezone_default`], and — like it — returns an **error** rather
/// than a value on a read failure, a missing policy, or a TERMINATING policy
/// ([`policy_usable`]), so the caller skips/retries the fire instead of firing
/// with a wrong default or into a policy that is cascading its own children away.
///
/// This must NOT degrade to `None` on a transient GET failure: `None` reaches the
/// mutating webhook, which stamps the origin default `Delete`, so an apiserver blip
/// against a policy whose `defaultDeletionPolicy` is `Retain`/`Orphan` would
/// silently downgrade the produced snapshot's retention to destructive `Delete`.
/// Deferring the fire (it re-fires idempotently on the next reconcile) is strictly
/// safer than persisting the wrong retention semantics. A genuine `None` here means
/// the policy exists but sets no default — then the webhook `Delete` default is
/// correct — never "we couldn't read it."
///
/// Known residual (not eliminated here): a TOCTOU window between this check and
/// the apply in [`create_scheduled_backup`] — the policy could start terminating
/// in between, and a late-fired child dangles, bounded by `failedJobsHistoryLimit`.
async fn policy_default_deletion_policy(
    ctx: &Context,
    policy_ref: &PolicyRef,
    schedule_ns: &str,
) -> Result<Option<DeletionPolicy>> {
    let policy_ns = policy_ref.namespace.as_deref().unwrap_or(schedule_ns);
    // Store-backed point read (#382 M2): a miss/cold store is live-confirmed
    // (`fetch_policy`), so the fail-the-fire error contract above is unchanged.
    let policy = io::fetch_policy(ctx, policy_ns, &policy_ref.name)
        .await?
        .ok_or_else(|| {
            Error::MissingDependency(format!("SnapshotPolicy {policy_ns}/{}", policy_ref.name))
        })?;
    if !policy_usable(&policy) {
        return Err(Error::MissingDependency(format!(
            "SnapshotPolicy {policy_ns}/{} is being deleted",
            policy_ref.name
        )));
    }
    Ok(policy.spec.default_deletion_policy)
}

/// Create a scheduled Snapshot CR for `policy_ref` (owner-ref to the schedule,
/// origin=scheduled). Server-side applied so re-firing the same slot converges
/// instead of erroring. `cell` carries the per-child name, source pin, and —
/// for a multi-repo fan-out child — the repository pin.
/// `default_deletion_policy` is resolved ONCE per policy by the caller
/// ([`fire_for_targets`], the audit-M10 GET hoist), not re-fetched per child.
async fn create_scheduled_backup(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
    cell: &MintCell,
    policy_ref: &PolicyRef,
    default_deletion_policy: Option<DeletionPolicy>,
) -> Result<()> {
    let backup_name = cell.name.as_str();
    let owner = io::owner_ref_for(schedule, "SnapshotSchedule")?;
    let mut labels = std::collections::BTreeMap::new();
    labels.insert(
        ORIGIN_LABEL.to_string(),
        kopiur_api::Origin::Scheduled.label_value().to_string(),
    );
    labels.insert(
        crate::consts::SCHEDULE_LABEL.to_string(),
        schedule.name_any(),
    );
    labels.insert(
        crate::consts::CONFIG_LABEL.to_string(),
        policy_ref.name.clone(),
    );

    // The schedule's effective cascade policy, stamped explicitly onto the child.
    let on_schedule_delete = kopiur_api::snapshot_schedule::effective_on_schedule_delete(
        schedule.spec.deletion.as_ref(),
    );
    // Fire-into-a-terminating-object guard: if the target-slot Snapshot already
    // exists AND is terminating, the force server-side apply below would silently
    // re-adopt (re-own) the CR mid-cleanup. Skip this fire; the next slot re-fires
    // with a fresh name. (Prefer the reflector store; live GET fallback.)
    if slot_fire_blocked_by_terminating(slot_twin(ctx, namespace, backup_name).await?.as_deref()) {
        tracing::info!(schedule = %schedule.name_any(), backup = %backup_name, "this slot's Snapshot is still being deleted; skipping this slot");
        return Ok(());
    }

    let mut backup = Snapshot::new(
        backup_name,
        scheduled_backup_spec(
            policy_ref,
            default_deletion_policy,
            on_schedule_delete,
            cell.source.clone(),
            cell.repository.clone(),
        ),
    );
    backup.metadata = io::child_meta(backup_name, namespace, labels, Some(owner));

    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    io::apply(&api, backup_name, &backup).await?;
    ctx.metrics
        .inc_schedule_backup_created(namespace, &schedule.name_any());
    tracing::info!(schedule = %schedule.name_any(), backup = %backup_name, policy = %policy_ref.name, deletion_policy = ?default_deletion_policy, "created scheduled Snapshot");
    Ok(())
}

pub(crate) use kopiur_api::expand::{MintCell, mint_cells};

/// Hard cap on one slot's members × repositories cross product. Above it the
/// slot is SKIPPED for that policy (Stalled-style condition + warning), never
/// partially minted: 400+ children per slot is a config mistake, and minting
/// them would bury the namespace in CRs and mover Jobs faster than anyone can
/// react.
const FANOUT_CAP: usize = 400;

/// **Pure.** The cap guard: whether crossing `members` source members with
/// `repos` repositories exceeds [`FANOUT_CAP`].
pub(crate) fn fanout_cap_exceeded(members: usize, repos: usize) -> bool {
    members.saturating_mul(repos) > FANOUT_CAP
}

/// A slot skipped by the fan-out cap, surfaced on the schedule's status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FanoutCapSkip {
    pub policy: String,
    pub members: usize,
    pub repos: usize,
}

/// What [`fire_for_targets`] did with a slot.
pub(crate) struct FireOutcome {
    /// Whether ANY target minted children whose names differ from the bare
    /// slot-stamped reconstruction (pvcSelector and/or multi-repo fan-out) —
    /// the `status.lastSchedule.snapshotRef` suppression input.
    pub fanned_out: bool,
    /// Slots skipped because members × repos exceeded [`FANOUT_CAP`].
    pub cap_skipped: Vec<FanoutCapSkip>,
}

/// **Pure.** What to do with one policy's slot, given its expanded members:
/// mint nothing (empty selector match), skip on the fan-out cap, or mint the
/// exact [`mint_cells`] cross product. Extracted so the fire loop's IO stays a
/// straight dispatch and the decision is unit-testable.
enum SlotMintPlan {
    /// The `pvcSelector` matched nothing — warn, mint nothing.
    NothingMatched,
    /// members × repos exceeds [`FANOUT_CAP`] — skip the whole slot for this
    /// policy (a partial mint would silently protect some members-on-some-repos
    /// with no record of which) and surface the condition.
    CapSkipped(FanoutCapSkip),
    /// Mint exactly these cells.
    Mint(Vec<MintCell>),
}

fn slot_mint_plan(
    policy: &SnapshotPolicy,
    policy_name: &str,
    base_name: &str,
    members: Option<Vec<kopiur_api::expand::ExpandedMember>>,
) -> SlotMintPlan {
    if members.as_ref().is_some_and(Vec::is_empty) {
        return SlotMintPlan::NothingMatched;
    }
    let member_count = members.as_ref().map_or(1, Vec::len);
    let repo_count = policy.spec.repositories.len().max(1);
    if fanout_cap_exceeded(member_count, repo_count) {
        return SlotMintPlan::CapSkipped(FanoutCapSkip {
            policy: policy_name.to_string(),
            members: member_count,
            repos: repo_count,
        });
    }
    SlotMintPlan::Mint(mint_cells(policy, base_name, members))
}

/// Fire one `Snapshot` per (resolved target policy × source member ×
/// repository) for the slot. Each single-repo Snapshot's name is
/// `<schedule>-<policy>-<slot>` for the fan-out form (so a multi-policy
/// schedule doesn't collide), or `<schedule>-<slot>` for the single `policyRef`
/// form (preserving the existing idempotent name); multi-repo children ride
/// [`mint_cells`]' naming.
async fn fire_for_targets(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
    slot: DateTime<Utc>,
) -> Result<FireOutcome> {
    // Whether ANY target policy fanned out (pvcSelector members and/or a
    // multi-repo dimension). The caller needs this because
    // `status.lastSchedule.snapshotRef` is reconstructed from the slot stamp
    // alone — under fan-out the real children are named `<base>-pvc-<slug>-<h8>`
    // (or `<base>-repo-…`), so that reconstruction would point at an object
    // that does not exist. A dangling ref is worse than none.
    let mut outcome = FireOutcome {
        fanned_out: false,
        cap_skipped: Vec::new(),
    };
    let targets = target_policy_refs(ctx, schedule, namespace).await?;
    let single = schedule.spec.policy_ref.is_some();
    let sched_name = schedule.name_any();
    for pref in &targets {
        let base_name = if single {
            scheduled_backup_name(&sched_name, slot)
        } else {
            format!("{sched_name}-{}-{}", pref.name, slot.format("%Y%m%d%H%M%S"))
        };
        // Expand `pvcSelector` sources into one child per matched PVC. A policy
        // with no selector yields `None` — mint exactly one unpinned child,
        // byte-for-byte the pre-#346 behavior.
        // Store-backed point read (#382 M2); a vanished policy maps to the
        // EXACT 404 error a bare `Api::get` used to raise here, so error
        // classification and the fire's skip/retry cadence are unchanged.
        let policy = io::fetch_policy(ctx, namespace, &pref.name)
            .await?
            .ok_or_else(|| fire_policy_not_found(&pref.name))?;
        let matched = crate::expand::match_pvcs(&ctx.client, &policy).await?;
        let members = crate::expand::expand_sources(&policy, &base_name, &matched)
            .map_err(|e| Error::Validation(e.to_string()))?;
        match slot_mint_plan(&policy, &pref.name, &base_name, members) {
            SlotMintPlan::NothingMatched => {
                outcome.fanned_out = true;
                // A selector that matched nothing is NOT an error — PVCs come
                // and go — but it is silent data loss if nobody says so, since
                // the schedule would look like it fired successfully.
                tracing::warn!(
                    schedule = %sched_name,
                    policy = %pref.name,
                    "pvcSelector matched no PersistentVolumeClaims; this slot backed up nothing"
                );
            }
            SlotMintPlan::CapSkipped(skip) => {
                tracing::warn!(
                    schedule = %sched_name,
                    policy = %pref.name,
                    members = skip.members,
                    repos = skip.repos,
                    cap = FANOUT_CAP,
                    "too many Snapshots for one slot; skipping this slot for the policy"
                );
                outcome.fanned_out = true;
                outcome.cap_skipped.push(skip);
            }
            SlotMintPlan::Mint(cells) => {
                // Inherit the recipe's defaultDeletionPolicy so the produced
                // Snapshot carries it BEFORE admission (else the webhook stamps
                // its origin default) — #238. Resolved ONCE PER POLICY (audit
                // M10: it is a per-policy fact — the old per-child GET
                // multiplied apiserver reads by the fan-out width). A read
                // failure/missing/terminating policy propagates so the fire is
                // skipped and retried, never firing with a wrong (destructive)
                // default.
                let default_deletion_policy =
                    policy_default_deletion_policy(ctx, pref, namespace).await?;
                if cells.len() != 1 || cells[0].name != base_name {
                    outcome.fanned_out = true;
                }
                for cell in &cells {
                    create_scheduled_backup(
                        ctx,
                        schedule,
                        namespace,
                        cell,
                        pref,
                        default_deletion_policy,
                    )
                    .await?;
                }
            }
        }
    }
    Ok(outcome)
}

/// **Pure.** The error the fire loop raises when a targeted policy vanished
/// between `target_policy_refs` and the fire — byte-identical to the 404 a
/// bare `Api::<SnapshotPolicy>::get` used to raise there (#382 M2), so the
/// [`Error::Kube`] classification, requeue cadence, and event text are
/// preserved now that the read goes through the miss-is-live-confirmed
/// [`io::fetch_policy`] kernel (whose `None` IS a confirmed 404).
fn fire_policy_not_found(name: &str) -> Error {
    use kube::Resource;
    use kube::core::response::{StatusDetails, StatusSummary};
    let plural = SnapshotPolicy::plural(&());
    let group = SnapshotPolicy::group(&());
    Error::Kube(kube::Error::Api(Box::new(kube::core::Status {
        status: Some(StatusSummary::Failure),
        code: 404,
        message: format!("{plural}.{group} \"{name}\" not found"),
        reason: "NotFound".to_string(),
        details: Some(StatusDetails {
            name: name.to_string(),
            group: group.into_owned(),
            kind: plural.into_owned(),
            uid: String::new(),
            causes: Vec::new(),
            retry_after_seconds: 0,
        }),
        metadata: None,
    })))
}

/// `error_policy` for the `SnapshotSchedule` controller.
pub fn error_policy(obj: Arc<SnapshotSchedule>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("SnapshotSchedule", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
