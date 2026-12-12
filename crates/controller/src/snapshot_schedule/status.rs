//! The schedule's status conditions: Ready, `TimezoneDefaultAmbiguous`, the
//! `ScheduleRunnable` gate, the `ReplacementHeld` / `HeldByOtherRun` markers and
//! the fan-out cap — each written from one place with BOTH polarities — plus
//! the transition guards and the not-due path's "must I write?" decision.

use kube::ResourceExt;

use kopiur_api::SnapshotSchedule;
use kopiur_api::common::{ReadinessSpec, TimezoneAmbiguity};

use super::fire::{FANOUT_CAP, FanoutCapSkip};
use super::runs::UnreadableRun;
use super::timing::ScheduleResolution;
#[cfg(doc)]
use super::{replace_plan, slot_blockers};
#[cfg(doc)]
use crate::consts;
use crate::io;
use crate::run_outcome::{RunHealth, fold_readiness, last_run_condition};

/// The `TimezoneDefaultAmbiguous` condition's current truthiness on `schedule.status`
/// (absent condition = not ambiguous). Lets the not-due path skip a status patch when
/// the freshly-computed ambiguity state already matches what's recorded — steady state
/// stays patch-free (no watch churn), while a resolved or newly-arisen ambiguity is
/// corrected promptly instead of lingering until the next fire.
pub(super) fn recorded_tz_ambiguous(schedule: &SnapshotSchedule) -> bool {
    schedule
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|c| c.type_ == crate::consts::SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION)
        .is_some_and(|c| c.status == "True")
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
///
/// #871: `health` is this pass's run-outcome fold. It always writes
/// `LastRunSucceeded` (both polarities), and — only under `readiness.mode:
/// RunOutcome` — may replace the `Ready=True` this function would otherwise
/// write with `Stalled`/`LastRunFailed` ([`fold_readiness`]; a schedule has no
/// manual trigger, so the trigger gate is always clear). Under the default
/// `Reconciled` mode `Ready` is exactly what it was before. A suspended
/// schedule is never gated: it stays `Ready=True/Suspended`.
pub(super) fn schedule_ready_status(
    schedule: &SnapshotSchedule,
    ambiguity: Option<&TimezoneAmbiguity>,
    hold: Option<ScheduleHold<'_>>,
    fanout_cap: Option<&[FanoutCapSkip]>,
    health: &RunHealth,
    readiness: ReadinessSpec,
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
    // Suspend wins (controller ruling): a paused schedule cannot run, so it
    // could never self-clear a run-outcome gate — it stays `Ready=True/Suspended`
    // while `LastRunSucceeded` below keeps reporting the real verdict.
    let override_ = if schedule.spec.schedule.suspend {
        None
    } else {
        fold_readiness(
            readiness.mode,
            readiness.failure_threshold,
            health,
            &crate::run_outcome::TriggerGate::Clear,
        )
    };
    let conditions = match &override_ {
        Some(o) => io::set_ready(&existing, Some(generation), o.outcome, o.reason, &o.message),
        None => io::set_ready(
            &existing,
            Some(generation),
            io::ReadyOutcome::Ready,
            reason,
            message,
        ),
    };
    let conditions = last_run_condition(&conditions, Some(generation), health);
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
pub(super) enum ScheduleHold<'a> {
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
pub(super) fn other_run_message(namespace: &str, run: &str) -> String {
    format!(
        "Waiting for Snapshot {namespace}/{run} (a manual or other run of this policy) to finish."
    )
}

/// Whether `status.conditions` already records the held-by-another-run state —
/// the transition guard for its Normal event (see
/// [`recorded_held_by_parked_run`]).
pub(super) fn recorded_held_by_other_run(schedule: &SnapshotSchedule) -> bool {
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
pub(super) fn recorded_held_by_parked_run(schedule: &SnapshotSchedule) -> bool {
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
pub(super) struct WaitFacts {
    /// The `TimezoneDefaultAmbiguous` state this pass resolved.
    pub(super) tz_ambiguous: bool,
    /// Whether `Replace` is holding this slot behind a parked run.
    pub(super) parked: bool,
    /// Whether a run this schedule did not start is holding this slot (#584).
    pub(super) other_run: bool,
    /// Whether this pass's run-outcome fold changed what status records — a
    /// newly completed slot, or a `LastRunSucceeded` condition not yet written
    /// (#871). Without it a finished run would surface only at the next fire.
    pub(super) outcome_changed: bool,
}

/// Whether `status.observedGeneration` lags `metadata.generation` — a spec edit
/// the status does not describe yet. An absent generation counts as `0`, matching
/// what [`schedule_ready_status`] writes, so this can never request a patch forever.
pub(super) fn observed_generation_stale(schedule: &SnapshotSchedule) -> bool {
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
pub(super) fn wait_needs_status_patch(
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
                || now.outcome_changed
                || observed_generation_stale(schedule)
        }
    }
}

/// Whether `status.conditions` already records the blocked-on-unreadable-run
/// gate. The transition guard for its Warning Event: this branch re-runs on
/// every hold requeue, and an Event per pass would bury the cluster's event log.
pub(super) fn recorded_blocked_on_unreadable(schedule: &SnapshotSchedule) -> bool {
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
