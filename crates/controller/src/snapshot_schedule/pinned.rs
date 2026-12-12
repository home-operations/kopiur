//! The pinned-slot branch of a schedule pass: re-pin on a timing change, then
//! exactly one of skip-expired / fire / hold-on-unreadable / wait, chosen by an
//! exhaustive match on the gated [`SlotDisposition`].

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use kube::runtime::controller::Action;

use kopiur_api::Snapshot;
use kopiur_api::snapshot_schedule::ScheduleRef;

use super::fire::{fire_for_targets, scheduled_backup_name};
use super::gate::{
    OTHER_RUN_HOLD_REQUEUE, SlotGate, UNREADABLE_RUN_HOLD_REQUEUE, foreign_run_holding,
};
use super::outcome::fired_status_body;
use super::reconcile::SchedulePass;
use super::replace::{ReplacePlan, replace_active_runs};
use super::runs::{UnreadableRun, classify_active_runs};
use super::status::{
    ScheduleHold, WaitFacts, other_run_message, recorded_blocked_on_unreadable,
    recorded_held_by_other_run, recorded_held_by_parked_run, wait_needs_status_patch,
};
use super::timing::{EffectiveSchedule, PinnedSlot, ScheduleResolution, resolve_pinned_slot};
use super::{SlotDisposition, slot_disposition};
use crate::error::Result;
use crate::io;

/// Reconcile a schedule whose `status.nextSchedule` is pinned at `slot`.
/// `children` is the pass's one `SCHEDULE_LABEL` population (its error is the
/// concurrency gate's to fail closed on).
pub(super) async fn reconcile_pinned_slot(
    pass: &SchedulePass<'_>,
    pinned: &ScheduleRef,
    slot: DateTime<Utc>,
    resolution: &ScheduleResolution,
    children: Result<Vec<Snapshot>>,
) -> Result<Action> {
    // The timezone and jitter window this slot was pinned with. Absent on legacy pins
    // (written before the respective field existed) → treated as "unchanged" so an
    // upgrade never churns the pin.
    // Effective zone/window + whether the pin is stale, honoring Degraded
    // semantics: `Resolved` invalidates iff a recorded value actually changed;
    // `Degraded` keeps the pin's own zone AND window and never invalidates (no
    // flap on a referent blip).
    let recorded = PinnedSlot {
        timezone: pinned.timezone.as_deref(),
        jitter: pinned.jitter.as_deref(),
        cron: pinned.cron.as_deref(),
    };
    let (eff, needs_recompute) =
        resolve_pinned_slot(&pass.schedule.spec.schedule.cron, recorded, resolution);
    // If an effective timing input changed since this slot was pinned (a
    // `spec.schedule.{cron,timezone,jitter}` edit or a repo `scheduleDefaults` change),
    // the pinned wall-clock instant is stale. Recompute deterministically via the
    // existing `next_fire` (croner + deterministic jitter — NO new randomness)
    // and re-pin with the new inputs without firing; the requeue re-enters and the
    // freshly-pinned slot fires when due. The equal case falls through untouched.
    if needs_recompute {
        return repin_after_timing_change(pass, &eff, recorded).await;
    }
    // Is a run currently active (an unfinished Snapshot owned by this
    // schedule)? Classified from the children slice fetched once above; a
    // list failure fails CLOSED here (propagates), never "no active runs".
    let items = children?;
    let runs = classify_active_runs(&items);
    let disposition = slot_disposition(&pass.schedule.spec.schedule, slot, pass.now, runs.active);
    let other_run = foreign_run_holding(pass, disposition, &items).await?;
    let gate = SlotGate::plan(
        pass.schedule,
        slot,
        pass.now,
        &items,
        runs,
        disposition,
        other_run,
    );
    // Exhaustive over the gated disposition. `blocker` is only ever `Some` on a
    // `Wait` (see `SlotGate::plan`), so the unreadable hold is a `Wait` arm.
    match gate.disposition {
        SlotDisposition::SkipExpired => skip_expired_slot(pass, &eff, slot, gate.hold()).await,
        SlotDisposition::Fire => fire_due_slot(pass, &eff, slot, &gate).await,
        SlotDisposition::Wait => match gate.blocker() {
            Some(blocked) => hold_on_unreadable(pass, &eff, blocked).await,
            None => wait_for_slot(pass, &eff, slot, resolution, &gate).await,
        },
    }
}

/// Re-pin after a timing input changed under the pin (see the caller).
async fn repin_after_timing_change(
    pass: &SchedulePass<'_>,
    eff: &EffectiveSchedule,
    recorded: PinnedSlot<'_>,
) -> Result<Action> {
    let next = pass.next_slot(eff)?;
    // Re-pinning for a timezone change CLEARS the runnable gate, and that
    // is correct rather than merely convenient: this path abandons the
    // stale slot and pins a fresh one in the future, so at this instant
    // there is no due slot for anything to hold shut. If the blocker is
    // still there when the new slot comes due, the concurrency path below
    // re-sets the gate (and re-Events) then.
    let (conditions, generation) = pass.ready_status(eff.ambiguity.as_ref(), None, None);
    pass.patch_status(serde_json::json!({
        "nextSchedule": eff.pin_json(next),
        "observedGeneration": generation,
        "conditions": conditions,
    }))
    .await?;
    tracing::info!(
        schedule = %pass.name,
        from_timezone = ?recorded.timezone, to_timezone = %eff.tz.name(),
        from_jitter = ?recorded.jitter, to_jitter = ?eff.jitter,
        from_cron = ?recorded.cron, to_cron = %eff.cron,
        "schedule cron, timezone or jitter changed; recomputed the next slot"
    );
    Ok(pass.requeue_until(next))
}

/// A slot expired past `startingDeadlineSeconds` must re-pin forward, or the
/// wait branch computes `(slot - now)` for a past instant and requeues
/// at the 1s floor forever with the pin stuck on the expired slot. Skip it
/// (CronJob missed-slot semantics), record the skip as a Normal event, and
/// pin the next upcoming slot.
async fn skip_expired_slot(
    pass: &SchedulePass<'_>,
    eff: &EffectiveSchedule,
    slot: DateTime<Utc>,
    hold: Option<ScheduleHold<'_>>,
) -> Result<Action> {
    let schedule = pass.schedule;
    let next = pass.next_slot(eff)?;
    let (conditions, generation) = pass.ready_status(eff.ambiguity.as_ref(), hold, None);
    pass.patch_status(serde_json::json!({
        "nextSchedule": eff.pin_json(next),
        "observedGeneration": generation,
        "conditions": conditions,
    }))
    .await?;
    io::publish_normal_event(
        pass.ctx,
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
        schedule = %pass.name, slot = %slot.to_rfc3339(), next = %next.to_rfc3339(),
        "skipped an expired slot (startingDeadlineSeconds); re-pinned forward"
    );
    Ok(pass.requeue_until(next))
}

/// Fire a due slot: cancel what `Replace` replaces, mint, record the run and
/// pin the next slot.
async fn fire_due_slot(
    pass: &SchedulePass<'_>,
    eff: &EffectiveSchedule,
    slot: DateTime<Utc>,
    gate: &SlotGate,
) -> Result<Action> {
    let schedule = pass.schedule;
    // `concurrencyPolicy: Replace`: cancel the runs this slot replaces
    // BEFORE minting, so the old mover is stopped rather than left
    // racing the new one. Exhaustive — the two hold variants are
    // unreachable here (they downgraded the disposition to `Wait`
    // above), but they are STATED rather than swept into a catch-all so
    // a future plan variant must decide its fire-time behavior.
    match &gate.replace {
        None | Some(ReplacePlan::Clear) => {}
        Some(ReplacePlan::Delete(victims)) => {
            replace_active_runs(pass.ctx, schedule, &pass.namespace, &pass.snap_api, victims)
                .await?;
        }
        Some(ReplacePlan::BlockedUnreadable(_) | ReplacePlan::HeldByParkedRun(_)) => {}
    }
    // Fire one Snapshot per resolved policy (single policyRef, or each
    // policySelector match — ADR-0005 §10). The single-ref form keeps the
    // slot-stamped name for lastSchedule.snapshotRef.
    let outcome = fire_for_targets(pass.ctx, schedule, &pass.namespace, slot).await?;
    let snapshot_ref = schedule
        .spec
        .policy_ref
        .as_ref()
        .filter(|_| !outcome.fanned_out)
        .map(|_| scheduled_backup_name(&pass.name, slot));
    let next = pass.next_slot(eff)?;
    let (conditions, generation) = pass.ready_status(
        eff.ambiguity.as_ref(),
        gate.hold(),
        Some(&outcome.cap_skipped),
    );
    // The run-outcome fields (`consecutiveFailures`, `lastCompletedRun`, …)
    // ride `patch_status`: the fold, never a constant (#871).
    let mut body = fired_status_body(slot, snapshot_ref, eff.pin_json(next));
    body["observedGeneration"] = serde_json::json!(generation);
    body["conditions"] = conditions;
    pass.patch_status(body).await?;
    Ok(pass.requeue_until(next))
}

/// A DUE slot held shut by a run this build cannot read. Unlike every other
/// `Wait`, this one never resolves on its own: `classify_active_runs` fails
/// closed on an unreadable phase (correctly — it may be a live run), but this
/// build can never see that phase become terminal, so under the default
/// `concurrencyPolicy: Forbid` the schedule stops firing PERMANENTLY while
/// every object involved still looks healthy. That is #359's shape one kind
/// removed, so it is surfaced on the SnapshotSchedule itself: a registered
/// structural gate (`ScheduleRunnable=False`) plus a one-shot Warning Event.
async fn hold_on_unreadable(
    pass: &SchedulePass<'_>,
    eff: &EffectiveSchedule,
    blocked: &UnreadableRun,
) -> Result<Action> {
    let schedule = pass.schedule;
    let (conditions, generation) = pass.ready_status(
        eff.ambiguity.as_ref(),
        Some(ScheduleHold::Unreadable(blocked)),
        None,
    );
    pass.patch_status(serde_json::json!({
        "observedGeneration": generation,
        "conditions": conditions,
    }))
    .await?;
    // Transition-guarded: this branch re-runs on every hold requeue, and
    // one Event per pass would bury the namespace's event log.
    if !recorded_blocked_on_unreadable(schedule) {
        io::publish_warning_event(
            pass.ctx,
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
        namespace = %pass.namespace,
        schedule = %pass.name,
        blocking_snapshot = %blocked.snapshot,
        phase = %blocked.phase,
        "schedule blocked by a run at an unrecognized phase"
    );
    Ok(Action::requeue(UNREADABLE_RUN_HOLD_REQUEUE))
}

/// Slot not yet due (or held by a self-clearing hold): wait until it is.
///
/// The ambiguity condition is otherwise
/// only rewritten on a status-patching path, so a resolved (or newly-arisen)
/// ambiguity could linger until the next fire. When resolution succeeded and
/// the freshly-computed state differs from what's recorded, patch just the
/// conditions; the equality guard keeps steady state patch-free, and a Degraded
/// pass is skipped entirely (it asserts nothing about ambiguity).
/// The runnable gate rides along for the same reason: `blocker` is `None`
/// here, so a schedule that was blocked and is now free clears the gate on
/// the first pass after the blocking Snapshot goes away. The
/// `ReplacementHeld` marker rides along too, in BOTH directions, so
/// entering the hold records it (arming the event's transition guard) and
/// the pool draining clears it.
///
/// Note this Degraded skip is now reachable for a schedule that sets its own
/// `spec.schedule.timezone`, because resolving the INHERITED jitter half still
/// needs the referent reads. That widens an existing behavior class rather
/// than adding one — the skip already applied to every inheriting schedule —
/// and it is self-correcting: these conditions are re-evaluated on the next
/// successful pass (the pin's own requeue, or the referent watch firing when
/// the policy/repository returns), so a stale `TimezoneDefaultAmbiguous` or
/// `ScheduleRunnable` lingers at most until then and never past the next fire.
///
/// A stale `observedGeneration` also forces the patch (#545): every spec
/// edit (a `suspend` toggle, a cron edit) bumps `metadata.generation`, and
/// without this the status — and Ready's reason — would keep describing the
/// old spec until the next fire.
///
/// A newly completed slot forces the patch too (#871), so `lastCompletedRun`,
/// the streak, `LastRunSucceeded` and (under `readiness.mode: RunOutcome`)
/// `Ready` report a finished run on the pass that sees it finish, not at the
/// next fire.
async fn wait_for_slot(
    pass: &SchedulePass<'_>,
    eff: &EffectiveSchedule,
    slot: DateTime<Utc>,
    resolution: &ScheduleResolution,
    gate: &SlotGate,
) -> Result<Action> {
    let schedule = pass.schedule;
    let held_recorded = recorded_held_by_parked_run(schedule);
    let other_recorded = recorded_held_by_other_run(schedule);
    let wait_now = WaitFacts {
        tz_ambiguous: eff.ambiguity.is_some(),
        parked: gate.parked_hold().is_some(),
        other_run: gate.other_run.is_some(),
        outcome_changed: pass.outcome_changed(),
    };
    // The hold events below are gated on THIS write: an event fires only on the
    // pass that records its condition. A `Degraded` pass writes nothing, so it
    // must emit nothing either — otherwise the unrecorded condition never arms
    // the transition guard and the event repeats on every requeue (15s for the
    // other-run hold, 1s for the parked one) for as long as resolution fails.
    let status_written = wait_needs_status_patch(schedule, resolution, wait_now);
    if status_written {
        let (conditions, generation) = pass.ready_status(eff.ambiguity.as_ref(), gate.hold(), None);
        pass.patch_status(serde_json::json!({
            "observedGeneration": generation,
            "conditions": conditions,
        }))
        .await?;
    }
    if let Some(parked) = gate.parked_hold() {
        announce_parked_hold(pass, parked, status_written && !held_recorded).await;
    }
    if let Some(other) = gate.other_run.as_deref() {
        announce_other_run_hold(pass, other, status_written && !other_recorded).await;
        return Ok(Action::requeue(OTHER_RUN_HOLD_REQUEUE));
    }
    let until = (slot - pass.now)
        .to_std()
        .unwrap_or(StdDuration::from_secs(1));
    Ok(Action::requeue(until.max(StdDuration::from_secs(1))))
}

/// `Replace` is declining to fire a DUE slot. That is benign and
/// self-clearing (unlike the unreadable hold), so it is a Normal
/// event rather than a Warning + structural gate — but it must not be
/// INVISIBLE: a schedule that silently stops firing is the #359 shape,
/// and a debug log alone leaves an operator watching `kubectl get
/// snapshots` with no explanation. Transition-gated on the condition just
/// written (`entering`), so it fires once on entering the hold, not once per
/// 1s requeue.
async fn announce_parked_hold(pass: &SchedulePass<'_>, parked: &str, entering: bool) {
    if entering {
        io::publish_normal_event(
            pass.ctx,
            pass.schedule,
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
        namespace = %pass.namespace, schedule = %pass.name, parked_run = %parked,
        "concurrencyPolicy: Replace is holding this slot behind the repository's \
         mover-Job concurrency cap"
    );
}

/// Held by a running run this schedule did not start (#584). Normal, not
/// Warning: it clears when that run finishes. Transition-gated on the
/// condition just written (`entering`), like the parked hold, so it fires once
/// on entering the hold.
async fn announce_other_run_hold(pass: &SchedulePass<'_>, other: &str, entering: bool) {
    if entering {
        io::publish_normal_event(
            pass.ctx,
            pass.schedule,
            kopiur_api::consts::OTHER_RUN_ACTIVE_REASON,
            "AwaitOtherRun",
            &other_run_message(&pass.namespace, other),
        )
        .await;
    }
    tracing::debug!(
        namespace = %pass.namespace, schedule = %pass.name, other_run = %other,
        "holding a due slot behind a run of the same policy this schedule did not start"
    );
}
