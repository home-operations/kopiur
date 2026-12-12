//! The first pin of a schedule (no `status.nextSchedule` yet): pin the upcoming
//! slot, and — under `runOnCreate` — fire one creation run first, held behind a
//! foreign run of the same policy like any due slot (#584).

use chrono::{DateTime, Utc};
use kube::ResourceExt;
use kube::runtime::controller::Action;

use kopiur_api::Snapshot;
use kopiur_api::common::TimezoneAmbiguity;

use super::fire::{fire_for_targets, scheduled_backup_name};
use super::gate::{OTHER_RUN_HOLD_REQUEUE, foreign_run_holding};
use super::outcome::fired_status_body;
use super::reconcile::SchedulePass;
use super::status::{ScheduleHold, other_run_message, recorded_held_by_other_run};
use super::timing::{EffectiveSchedule, ScheduleResolution, first_pin};
use super::{SlotDisposition, should_run_on_create};
use crate::error::Result;
use crate::io;

/// First reconcile (nextSchedule not yet pinned). Choose the timing inputs to pin:
/// the resolved zone/window, or UTC with no jitter when Degraded (self-heals —
/// once referents recover, the pinned-slot branch recomputes into the inherited
/// zone/window exactly once).
pub(super) async fn reconcile_first_pin(
    pass: &SchedulePass<'_>,
    resolution: &ScheduleResolution,
    children: Result<Vec<Snapshot>>,
) -> Result<Action> {
    let schedule = pass.schedule;
    let eff = first_pin(&schedule.spec.schedule.cron, resolution);
    let next = pass.next_slot(&eff)?;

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
        return fire_on_create(pass, &eff, next, children).await;
    }

    // No runOnCreate: pin the next slot without firing (GitOps-friendly default).
    let (conditions, generation) = pass.ready_status(eff.ambiguity.as_ref(), None, None);
    pass.patch_status(serde_json::json!({
        "nextSchedule": eff.pin_json(next),
        "observedGeneration": generation,
        "conditions": conditions,
    }))
    .await?;
    Ok(pass.requeue_until(next))
}

/// The `runOnCreate` creation run, then the first pin.
async fn fire_on_create(
    pass: &SchedulePass<'_>,
    eff: &EffectiveSchedule,
    next: DateTime<Utc>,
    children: Result<Vec<Snapshot>>,
) -> Result<Action> {
    let schedule = pass.schedule;
    // #584: the creation run is a FIRE like any due slot, so `Forbid`/`Replace`
    // hold it behind a `Running` run of the same policy this schedule did not
    // start. Nothing is pinned while held, so this branch re-runs and the
    // creation run still fires once that run finishes. Same pure helpers as the
    // pinned path; a read error fails CLOSED by propagating. The children
    // population is only consulted (and its error only surfaced) when the
    // policy actually needs the check.
    if super::needs_other_run_check(
        schedule.spec.schedule.concurrency_policy,
        SlotDisposition::Fire,
    ) {
        let own = children?;
        if let Some(other) = foreign_run_holding(pass, SlotDisposition::Fire, &own).await? {
            return hold_run_on_create(pass, &other, &eff.ambiguity).await;
        }
    }
    // metadata.creationTimestamp is a k8s-openapi `Time` wrapping a jiff
    // `Timestamp`; convert via unix seconds to chrono (matches snapshot_policy).
    let anchor = schedule
        .creation_timestamp()
        .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
        .unwrap_or(pass.now);
    let outcome = fire_for_targets(pass.ctx, schedule, &pass.namespace, anchor).await?;
    let snapshot_ref = schedule
        .spec
        .policy_ref
        .as_ref()
        .filter(|_| !outcome.fanned_out)
        .map(|_| scheduled_backup_name(&pass.name, anchor));
    // First reconcile: no prior run of this schedule exists, so no blocker.
    let (conditions, generation) =
        pass.ready_status(eff.ambiguity.as_ref(), None, Some(&outcome.cap_skipped));
    // The run-outcome fields ride `patch_status`: the fold, never a constant (#871).
    let mut body = fired_status_body(anchor, snapshot_ref, eff.pin_json(next));
    body["observedGeneration"] = serde_json::json!(generation);
    body["conditions"] = conditions;
    pass.patch_status(body).await?;
    Ok(pass.requeue_until(next))
}

/// Hold a `runOnCreate` first fire behind `other`, a `Running` run of the same
/// policy this schedule did not start (#584). Records `HeldByOtherRun=True` and
/// emits one Normal event on entering the hold. Nothing is pinned, so the next
/// pass re-enters the first-pin branch and fires the creation run once `other`
/// finishes. Transition-gated like the pinned path: while the hold is already
/// recorded and the generation is current, a pass writes and emits nothing.
async fn hold_run_on_create(
    pass: &SchedulePass<'_>,
    other: &str,
    tz_ambiguity: &Option<TimezoneAmbiguity>,
) -> Result<Action> {
    let (ctx, schedule, namespace) = (pass.ctx, pass.schedule, pass.namespace.as_str());
    let recorded = recorded_held_by_other_run(schedule);
    let generation_stale = schedule.status.as_ref().and_then(|s| s.observed_generation)
        != schedule.metadata.generation;
    if !recorded || generation_stale || pass.outcome_changed() {
        let (conditions, generation) = pass.ready_status(
            tz_ambiguity.as_ref(),
            Some(ScheduleHold::OtherRun(other)),
            None,
        );
        pass.patch_status(serde_json::json!({
            "observedGeneration": generation,
            "conditions": conditions,
        }))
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
