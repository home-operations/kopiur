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
//!
//! Layout, by responsibility:
//! - [`reconcile()`] (here) — the entry point; `reconcile::reconcile_inner`
//!   orders the pass and dispatches to the pinned-slot or first-pin branch.
//! - `cron_slot` — pure cron-slot math shared by every schedule-driven reconciler.
//! - `timing` — the pinned slot's timing inputs and when a pin is stale.
//! - `disposition` — what to do with a pinned slot (fire / skip / wait).
//! - `resolve` — target policies and the inherited timezone / jitter.
//! - `runs` / `replace` — the concurrency gate's view of in-flight runs, and
//!   `concurrencyPolicy: Replace`.
//! - `gate` — the per-slot concurrency gate and the hold it asserts.
//! - `pinned` / `first_run` — the pinned-slot branches and the first pin
//!   (`runOnCreate`).
//! - `fire` — minting the scheduled `Snapshot`s for a slot.
//! - `history` — the children population, the failed-history bound and the
//!   `onScheduleDelete` propagation.
//! - `outcome` — the per-slot run-outcome fold (`status.lastCompletedRun`,
//!   `consecutiveFailures`) and the failed-history prune guard (#871).
//! - `status` — the schedule's conditions and when the wait path writes them.

use std::sync::Arc;

use kube::ResourceExt;
use kube::runtime::controller::Action;

use kopiur_api::SnapshotSchedule;

use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};

/// Parse Go-style duration strings used in the CRD (`30m`, `1h`, `90s`).
/// Re-exported from `kopiur-api` so the admission validator and every
/// reconciler (schedules, maintenance, replication, restore `waitTimeout`)
/// parse the exact same grammar.
pub use kopiur_api::parse_go_duration;

mod cron_slot;
pub(crate) use cron_slot::{SLOT_REQUEUE_CAP, SLOT_REQUEUE_RUNNING};
pub use cron_slot::{cron_spec_slot, next_fire, should_fire_now, sleep_until_slot};

mod disposition;
mod fire;
mod first_run;
mod gate;
mod history;
mod outcome;
mod pinned;
mod policy_guard;
mod reconcile;
mod replace;
mod resolve;
mod runs;
mod status;
mod timing;

use reconcile::reconcile_inner;

pub use disposition::{
    SlotDisposition, concurrency_allows, missed_deadline, should_create_backup,
    should_run_on_create, slot_disposition,
};
pub(crate) use fire::{FANOUT_CAP, fanout_cap_exceeded};
pub use history::children_needing_cascade_stamp;
pub(crate) use history::{failed_rows_to_prune, snapshot_terminal_time};
pub use replace::{ReplacePlan, replace_plan};
pub use runs::{
    ActiveRun, ActiveRuns, UnreadableRun, classify_active_runs, first_foreign_run,
    needs_other_run_check, slot_blockers,
};
pub use timing::{PinnedSlot, pin_needs_recompute};
#[cfg(test)]
pub(crate) use timing::{jitter_defaults, tz_defaults};

/// Whether a `SnapshotPolicy` with the given `labels` matches a `policySelector`
/// (ADR-0005 §10). Pure decision (the `Api::list` IO is the caller's).
///
/// The matcher itself is [`kopiur_api::expand::labels_match_selector`], where the
/// web UI can reach it too: it answers "which schedules fire this policy?" for
/// the policy detail screen, and a second copy over there implemented only
/// `matchLabels`. This alias keeps the schedule-shaped name at the call sites
/// that read best with it.
pub use kopiur_api::expand::labels_match_selector as policy_matches_selector;

pub(crate) use kopiur_api::expand::{MintCell, mint_cells};

/// Reconcile a `SnapshotSchedule`.
#[tracing::instrument(skip(schedule, ctx), fields(kind = "SnapshotSchedule", namespace = %schedule.namespace().unwrap_or_default(), name = %schedule.name_any()))]
pub async fn reconcile(schedule: Arc<SnapshotSchedule>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the SnapshotSchedule reflector synced (the
    // applier gates on `store.wait_until_ready()`), so the breaker's owner lookup
    // (`schedule_owner_lookup`) can trust the store. See `Context::mark_schedule_synced`.
    ctx.mark_schedule_synced();
    let start = std::time::Instant::now();
    // #887: a child the apiserver rejected is surfaced as a non-terminal
    // `Stalled=True`, and cleared once a pass applies it.
    let result = crate::io::surface_child_rejection_in_namespace(
        &ctx.client,
        schedule.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&schedule, &ctx)),
    )
    .await;
    ctx.metrics
        .record_reconcile("SnapshotSchedule", start.elapsed().as_secs_f64());
    result
}

/// `error_policy` for the `SnapshotSchedule` controller.
pub fn error_policy(obj: Arc<SnapshotSchedule>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("SnapshotSchedule", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
