//! The concurrency gate for one DUE pinned slot: which runs hold it (own,
//! unreadable, parked behind the repository cap, or started elsewhere — #584),
//! the `concurrencyPolicy: Replace` plan, and the single [`ScheduleHold`] every
//! status write of the pass asserts or clears.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};

use kopiur_api::{ConcurrencyPolicy, Snapshot, SnapshotSchedule};

use super::reconcile::SchedulePass;
use super::replace::{ReplacePlan, replace_plan};
use super::resolve::target_policy_refs;
use super::runs::{
    ActiveRuns, UnreadableRun, first_foreign_run, needs_other_run_check, slot_blockers,
};
use super::status::ScheduleHold;
use super::{SlotDisposition, should_fire_now};
use crate::error::Result;
use crate::io;

/// Requeue while a `SnapshotSchedule` is held by a run whose phase this build
/// cannot read (`ScheduleRunnable=False`). The ordinary concurrency wait
/// requeues at the 1s floor because it expects the run to finish in seconds;
/// this hold cannot clear until an operator acts, so a 1s cadence would spin the
/// reconciler (and re-log) forever. 10 min keeps the warning recurring often
/// enough to be noticed without becoming the noise.
pub(super) const UNREADABLE_RUN_HOLD_REQUEUE: StdDuration = StdDuration::from_secs(10 * 60);

/// Requeue while a due slot is held by a run this schedule did not start
/// (`HeldByOtherRun=True`, #584). The schedule OWNS its own children, so their
/// status changes wake it at once; a manual or other-schedule run is not owned,
/// so nothing wakes the schedule when it finishes. Poll instead — often enough
/// that the held slot fires soon after, rarely enough not to spin for the hours
/// a large backup can take.
pub(super) const OTHER_RUN_HOLD_REQUEUE: StdDuration = StdDuration::from_secs(15);

/// What the concurrency gate decided for one pinned slot this pass.
pub(super) struct SlotGate {
    /// The final disposition, after every hold downgraded it.
    pub(super) disposition: SlotDisposition,
    /// The `concurrencyPolicy: Replace` plan (`None` for other policies, or
    /// when there was nothing to replace).
    pub(super) replace: Option<ReplacePlan>,
    /// A run of a target policy this schedule did not start that holds the
    /// slot (#584).
    pub(super) other_run: Option<String>,
    /// This schedule's own in-flight runs.
    runs: ActiveRuns,
    /// Whether `runs.unreadable` is actually holding a due slot shut.
    blocked: bool,
}

impl SlotGate {
    /// **Pure.** Fold the `Replace` plan and the foreign-run hold into the
    /// slot's `disposition`.
    pub(super) fn plan(
        schedule: &SnapshotSchedule,
        slot: DateTime<Utc>,
        now: DateTime<Utc>,
        items: &[Snapshot],
        runs: ActiveRuns,
        disposition: SlotDisposition,
        other_run: Option<String>,
    ) -> Self {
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
                .then(|| replace_plan(items, slot)),
        };
        // The two refuse-to-fire plans downgrade the disposition, so the
        // pin is kept and the requeue re-enters (exactly the `Wait` contract).
        let disposition = match &replace {
            None | Some(ReplacePlan::Clear | ReplacePlan::Delete(_)) => disposition,
            Some(ReplacePlan::BlockedUnreadable(_) | ReplacePlan::HeldByParkedRun(_)) => {
                SlotDisposition::Wait
            }
        };
        // The blocker only MATTERS when it is actually holding a due slot shut:
        // under `concurrencyPolicy: Allow` an unreadable run does not block, and
        // a suspended or not-yet-due schedule is not being held by anything.
        // Computed once here so every status write below either sets or CLEARS
        // the `ScheduleRunnable` gate from the same fact.
        let blocked = disposition == SlotDisposition::Wait
            && !schedule.spec.schedule.suspend
            && should_fire_now(slot, now);
        SlotGate {
            disposition,
            replace,
            other_run,
            runs,
            blocked,
        }
    }

    /// The run `Replace` is waiting on behind the repository's concurrency
    /// cap. Exhaustive over the plan.
    pub(super) fn parked_hold(&self) -> Option<&str> {
        match &self.replace {
            Some(ReplacePlan::HeldByParkedRun(name)) => Some(name.as_str()),
            None
            | Some(
                ReplacePlan::Clear | ReplacePlan::Delete(_) | ReplacePlan::BlockedUnreadable(_),
            ) => None,
        }
    }

    /// The unreadable run holding this due slot shut, if any.
    pub(super) fn blocker(&self) -> Option<&UnreadableRun> {
        self.runs.unreadable.as_ref().filter(|_| self.blocked)
    }

    /// The ONE hold fact every status write of this pass asserts (or clears).
    /// The unreadable gate wins when both could apply — `replace_plan` already
    /// gives it precedence, so this only re-states that ordering.
    pub(super) fn hold(&self) -> Option<ScheduleHold<'_>> {
        match (
            self.blocker(),
            self.parked_hold(),
            self.other_run.as_deref(),
        ) {
            (Some(b), _, _) => Some(ScheduleHold::Unreadable(b)),
            (None, Some(p), _) => Some(ScheduleHold::ParkedRun(p)),
            (None, None, Some(o)) => Some(ScheduleHold::OtherRun(o)),
            (None, None, None) => None,
        }
    }
}

/// #584: `Forbid` and `Replace` must also see runs this schedule did not
/// start — a manual `snapshot now`, another schedule, a hand-written CR —
/// for the same target policy. Only read when the slot is about to fire
/// (the store read is in-process; a cold store falls back to a live LIST,
/// and a read error fails CLOSED by propagating, never "nothing running").
/// A foreign run downgrades the Fire to a Wait BEFORE the `Replace` plan
/// is computed ([`SlotGate::plan`]), so `Replace` deletes nothing: it never
/// cancels a run it does not own, and holding the whole slot (its own prior
/// run included) until the foreign run finishes is the safe answer.
pub(super) async fn foreign_run_holding(
    pass: &SchedulePass<'_>,
    disposition: SlotDisposition,
    own: &[Snapshot],
) -> Result<Option<String>> {
    if !needs_other_run_check(pass.schedule.spec.schedule.concurrency_policy, disposition) {
        return Ok(None);
    }
    let targets = target_policy_refs(pass.ctx, pass.schedule, &pass.namespace).await?;
    let rows = io::namespace_snapshots(pass.ctx, &pass.namespace).await?;
    Ok(first_foreign_run(&slot_blockers(
        &rows,
        own,
        &pass.namespace,
        &targets,
    )))
}
