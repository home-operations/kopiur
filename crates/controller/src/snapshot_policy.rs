//! The `SnapshotPolicy` reconciler — the *recipe* (ADR §4.4).
//!
//! Responsibilities:
//! 1. Defensive re-validation via `api::validate`.
//! 2. Resolve identity via `api::identity` and pin it to `status.resolved`.
//! 3. Enforce GFS retention by calling `api::retention::select_kept` over the
//!    matching `Snapshot` CRs and deleting those outside the kept set (deletion
//!    goes through the `Snapshot` finalizer path, never a raw snapshot delete).
//!
//! The retention selection is reused verbatim from `api::retention` — this
//! module only adapts `Snapshot` CRs to its `SnapshotLike` trait and decides which
//! CRs to delete, both of which are pure and unit-tested here.
//!
//! Layout, by responsibility:
//! - [`reconcile()`] (here) — the entry point; `reconcile::reconcile_inner` is the
//!   live-policy pass, a flat sequence of the steps below.
//! - `retention` — pure retention / history-bound / pin-backfill selections.
//! - `prune` — executing those selections against the apiserver.
//! - `readiness` — per-repository targets, the ready subset and its gate.
//! - `cascade` — the deletion-cascade finalizer.
//! - `cache_reset` — the on-request persistent cache reset.
//! - `adoption_pass` / `adopt` — auto-adoption of discovered snapshots.
//! - `verify_fold` / `verify_schedule` — the verification status fold, and the
//!   verify scheduling grid.
//! - `verify_queue` — the `VerificationQueued` condition for verifies waiting
//!   behind a repository's verify cap (#892).
//! - `status` — condition projection and the final status body.
//! - `identity` — identity resolution and the `status.resolved` mirror.

use std::sync::Arc;

use kube::ResourceExt;
use kube::runtime::controller::Action;

use kopiur_api::SnapshotPolicy;

use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};

mod adopt;
mod adoption_pass;
mod cache_reset;
mod cascade;
mod identity;
mod prune;
mod prune_guard;
mod readiness;
mod reconcile;
mod retention;
mod run_outcome;
mod status;
mod trigger;
mod trigger_fold;
mod trigger_gate;
mod trigger_mint;
mod trigger_run_hash;
mod verify_fold;
mod verify_queue;
mod verify_schedule;

use cache_reset::{CACHE_RESET_RETRY, CacheReset, cache_reset_step};
pub(crate) use prune_guard::policy_cells_folded_through;
use reconcile::reconcile_inner;

pub use cascade::{PolicyCascadePlan, plan_policy_cascade};
pub use identity::{config_identity, config_identity_for_path, recorded_lookup_for_path};
pub use readiness::repository_summary_string;
pub use retention::{
    backups_to_delete, consecutive_failures, latest_successful_end_time,
    manual_failed_snapshots_to_prune, partition_retention_prune, repository_pin_backfill_patches,
    unchanged_snapshots_to_prune,
};

/// The retention population and its bucketing live in
/// [`kopiur_api::retention`], where the web UI's "would retention keep this?"
/// preview can reach them: a preview built from a different population, or
/// bucketed differently, answers about a set this reconciler will never
/// evaluate. Re-exported under the names this module has always used so its
/// call sites and its behaviour are unchanged.
pub use kopiur_api::retention::{SnapshotRetentionView, retention_group_key, retention_view};

// RFC3339 → unix seconds (`None` when malformed, so a bad `status.lastVerified`
// leaves its gauge unset); re-exported for the Restore reconciler's duration gauge.
pub(crate) use kopiur_api::common::rfc3339_unix_secs;

/// Reconcile a `SnapshotPolicy`.
#[tracing::instrument(skip(config, ctx), fields(kind = "SnapshotPolicy", namespace = %config.namespace().unwrap_or_default(), name = %config.name_any()))]
pub async fn reconcile(config: Arc<SnapshotPolicy>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the SnapshotPolicy reflector completed its
    // initial LIST (the applier gates reconciles on `store.wait_until_ready()`),
    // so the `fetch_policy` point-read kernel may serve from `ctx.config_store`
    // from here on. The RELIABLE synced signal — see `Context::mark_config_synced`.
    ctx.mark_config_synced();
    let start = std::time::Instant::now();
    // The cache reset does not depend on the rest of the reconcile (a policy
    // whose repository is missing can still drop its cache), and while one is
    // pending the policy comes back for it on a short cadence.
    let reset = cache_reset_step(&config, &ctx).await;
    // #887: a child the apiserver rejected (a verify Job, say) is surfaced as
    // a non-terminal `Stalled=True`, and cleared once a pass applies it.
    let result = crate::io::surface_child_rejection_in_namespace(
        &ctx.client,
        config.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&config, &ctx)),
    )
    .await;
    // Resolving, adopting and verifying all need the repository's route.
    let result = crate::io::surface_unreadable_repository(
        &ctx.client,
        config.as_ref(),
        crate::io::HeldCondition::Ready,
        result,
    )
    .await;
    ctx.metrics
        .record_reconcile("SnapshotPolicy", start.elapsed().as_secs_f64());
    match (reset, result) {
        (Ok(CacheReset::Pending), Ok(_)) => Ok(Action::requeue(CACHE_RESET_RETRY)),
        (Err(e), Ok(_)) => Err(e),
        (_, result) => result,
    }
}

/// `error_policy` for the `SnapshotPolicy` controller.
pub fn error_policy(obj: Arc<SnapshotPolicy>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("SnapshotPolicy", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
