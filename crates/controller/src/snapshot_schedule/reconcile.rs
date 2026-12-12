//! `reconcile_inner` — the schedule pass, as a flat sequence: validate →
//! maintain the children population → resolve the effective timing → dispatch
//! to the pinned-slot branch (`super::pinned`) or the first pin
//! (`super::first_run`). Each branch's body lives in the module that owns it.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::{ReadinessSpec, TimezoneAmbiguity, effective_readiness};
use kopiur_api::{Snapshot, SnapshotSchedule, validate};

use super::fire::FanoutCapSkip;
use super::first_run::reconcile_first_pin;
use super::history::{maintain_children, schedule_children};
use super::next_fire;
use super::outcome::{
    ScheduleOutcomeFold, completed_slots_since, fold_schedule_outcome, recorded_run_at,
    schedule_run_health, with_outcome,
};
use super::pinned::reconcile_pinned_slot;
use super::resolve::resolve_effective_schedule;
use super::status::{ScheduleHold, schedule_ready_status};
use super::timing::EffectiveSchedule;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;
use crate::run_outcome::RunHealth;

/// The per-pass facts every branch of a schedule reconcile reads.
pub(super) struct SchedulePass<'a> {
    pub(super) ctx: &'a Context,
    pub(super) schedule: &'a SnapshotSchedule,
    pub(super) api: Api<SnapshotSchedule>,
    pub(super) snap_api: Api<Snapshot>,
    pub(super) namespace: String,
    pub(super) name: String,
    /// The deterministic-jitter seed: the schedule UID (name as a fallback).
    pub(super) seed: String,
    pub(super) now: DateTime<Utc>,
    /// This pass's run-outcome fold (#871), computed ONCE from the children
    /// population and carried by every status write ([`Self::patch_status`]).
    pub(super) outcome: ScheduleOutcomeFold,
    /// [`Self::outcome`] as the shared readiness input.
    pub(super) health: RunHealth,
    /// The effective `spec.readiness`.
    pub(super) readiness: ReadinessSpec,
}

impl SchedulePass<'_> {
    /// The next slot strictly after `now` under `eff`'s timing inputs
    /// ([`next_fire`]: croner + deterministic jitter — no new randomness).
    pub(super) fn next_slot(&self, eff: &EffectiveSchedule) -> Result<DateTime<Utc>> {
        next_fire(
            &self.schedule.spec.schedule.cron,
            eff.window(),
            &self.seed,
            self.now,
            eff.tz,
        )
    }

    /// One merge-patch of the schedule's status, always carrying this pass's
    /// run-outcome fields ([`with_outcome`]) so no write path can record a
    /// stale streak.
    pub(super) async fn patch_status(&self, status: serde_json::Value) -> Result<()> {
        io::patch_status(&self.api, &self.name, with_outcome(status, &self.outcome)).await
    }

    /// [`schedule_ready_status`] with this pass's run health and readiness.
    pub(super) fn ready_status(
        &self,
        ambiguity: Option<&TimezoneAmbiguity>,
        hold: Option<ScheduleHold<'_>>,
        fanout_cap: Option<&[FanoutCapSkip]>,
    ) -> (serde_json::Value, i64) {
        schedule_ready_status(
            self.schedule,
            ambiguity,
            hold,
            fanout_cap,
            &self.health,
            self.readiness,
        )
    }

    /// Whether status must be written for the run outcome alone: a newly
    /// folded slot, or a `LastRunSucceeded` condition not yet recorded (a
    /// schedule written by an older build).
    pub(super) fn outcome_changed(&self) -> bool {
        let recorded = self.schedule.status.as_ref().is_some_and(|s| {
            s.conditions
                .iter()
                .any(|c| c.type_ == kopiur_api::consts::LAST_RUN_SUCCEEDED_CONDITION)
        });
        self.outcome.changed || !recorded
    }

    /// Requeue for a freshly-pinned `next` slot (60s if it is somehow not in
    /// the future, never under the 1s floor).
    pub(super) fn requeue_until(&self, next: DateTime<Utc>) -> Action {
        let until = (next - self.now)
            .to_std()
            .unwrap_or(StdDuration::from_secs(60));
        Action::requeue(until.max(StdDuration::from_secs(1)))
    }
}

pub(super) async fn reconcile_inner(schedule: &SnapshotSchedule, ctx: &Context) -> Result<Action> {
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
    maintain_children(ctx, schedule, &snap_api, &sched_name, &children).await;
    // #871: fold every fully-finished slot newer than the recorded outcome,
    // oldest first. A list error folds nothing (the recorded outcome stands),
    // never "no runs".
    let recorded_at = recorded_run_at(schedule.status.as_ref());
    let finished = children
        .as_ref()
        .map(|c| completed_slots_since(c, &sched_name, recorded_at))
        .unwrap_or_default();
    let outcome = fold_schedule_outcome(schedule.status.as_ref(), finished);
    let health = schedule_run_health(&outcome);

    let pass = SchedulePass {
        ctx,
        schedule,
        api,
        snap_api,
        namespace,
        name: sched_name,
        seed: schedule.uid().unwrap_or_else(|| schedule.name_any()),
        now: Utc::now(),
        outcome,
        health,
        readiness: effective_readiness(schedule.spec.readiness.as_ref()),
    };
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
    let resolution = resolve_effective_schedule(ctx, schedule, &pass.namespace).await;

    // The previously-pinned slot (status.nextSchedule) is the one that may now be
    // due. If absent (first reconcile), compute the upcoming slot from now and
    // pin it without firing (GitOps-friendly: runOnCreate defaults false).
    let pinned = schedule
        .status
        .as_ref()
        .and_then(|s| s.next_schedule.as_ref());
    let pinned_slot = pinned
        .and_then(|r| r.at.as_deref())
        .and_then(kopiur_api::common::parse_rfc3339_utc);

    if let (Some(pinned), Some(slot)) = (pinned, pinned_slot) {
        return reconcile_pinned_slot(&pass, pinned, slot, &resolution, children).await;
    }
    reconcile_first_pin(&pass, &resolution, children).await
}
