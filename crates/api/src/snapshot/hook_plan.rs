//! Whether a `Snapshot` run owes its policy's `afterSnapshot` hooks (#829).
//!
//! `afterSnapshot` hooks are the second half of a pair — resume what
//! `beforeSnapshot` quiesced, scale back up what it scaled down. They run at
//! the END of a run, against the live `SnapshotPolicy`, so the end-of-run gate
//! cannot tell "this run was launched with afterSnapshot hooks" from "the
//! policy gained them later". Without that distinction, adding hooks to a
//! policy fires them for every older terminal `Snapshot` of it — including one
//! that failed hours earlier and never quiesced anything, where a "scale back
//! up" hook resurrects a workload that was stopped on purpose.
//!
//! So the run decides ONCE, at launch, before any `beforeSnapshot` hook runs:
//! [`PostHookPlan`] is pinned in `status.hooks.postPlan`, and
//! [`post_hook_decision`] reads that pin instead of the live policy's shape.
//! A policy edit after launch can change what an armed run's hooks DO (the live
//! list still runs, so a fixed hook takes effect), but never WHETHER the run
//! owes them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::HookExecutionStatus;
use crate::snapshot_policy::Hooks;

/// The run's launch-time commitment to `afterSnapshot` hooks, pinned in
/// `status.hooks.postPlan` before the first `beforeSnapshot` hook runs.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
pub enum PostHookPlan {
    /// The policy had `afterSnapshot` hooks when the run launched: the run owes
    /// them exactly once when it ends, whether it succeeded or failed.
    Armed,
    /// The policy had no `afterSnapshot` hooks when the run launched: none run
    /// for it, even if the policy gains some later.
    NotArmed,
}

impl PostHookPlan {
    /// The plan for a run launching against `hooks` (the policy's
    /// `spec.hooks`; `None` = no hooks block).
    ///
    /// ```
    /// use kopiur_api::snapshot::PostHookPlan;
    /// use kopiur_api::snapshot_policy::Hooks;
    ///
    /// assert_eq!(PostHookPlan::for_hooks(None), PostHookPlan::NotArmed);
    /// assert_eq!(PostHookPlan::for_hooks(Some(&Hooks::default())), PostHookPlan::NotArmed);
    /// ```
    pub fn for_hooks(hooks: Option<&Hooks>) -> Self {
        match hooks {
            Some(h) if !h.after_snapshot.is_empty() => PostHookPlan::Armed,
            Some(_) | None => PostHookPlan::NotArmed,
        }
    }
}

/// What a terminal `Snapshot` does about `afterSnapshot` hooks on this pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostHookDecision {
    /// `status.hooks.postCompletedAt` is stamped: the hooks already ran (or the
    /// run gave up on them). Nothing to do, ever again.
    Done,
    /// The run never owed `afterSnapshot` hooks: it launched without them, or
    /// it never launched at all (a failure before the launch commit point).
    NotOwed,
    /// The run owes the policy's `afterSnapshot` hooks: run them, then stamp
    /// `postCompletedAt`.
    Run,
}

/// Decide whether a terminal run owes its `afterSnapshot` hooks, from its
/// `status.hooks` alone — never from the live policy's shape (#829).
///
/// A `Snapshot` without a pinned `postPlan` predates the pin (it was created
/// by an older controller, or it failed before reaching launch). For those the
/// only trustworthy evidence that the run was launched with hooks is
/// `preCompletedAt`: a run whose `beforeSnapshot` hooks ran is exactly the run
/// whose quiesce must be paired with a resume, so it is treated as armed. One
/// without it — a run that failed before launch, or one launched against a
/// hook-less policy — is not, so a policy gaining hooks later cannot reach it.
///
/// ```
/// use kopiur_api::snapshot::{HookExecutionStatus, PostHookDecision, PostHookPlan, post_hook_decision};
///
/// // The #829 shape: a run that ended before the policy had any hooks.
/// assert_eq!(post_hook_decision(None), PostHookDecision::NotOwed);
/// let armed = HookExecutionStatus { post_plan: Some(PostHookPlan::Armed), ..Default::default() };
/// assert_eq!(post_hook_decision(Some(&armed)), PostHookDecision::Run);
/// ```
pub fn post_hook_decision(status: Option<&HookExecutionStatus>) -> PostHookDecision {
    let Some(status) = status else {
        return PostHookDecision::NotOwed;
    };
    if status.post_completed_at.is_some() {
        return PostHookDecision::Done;
    }
    match status.post_plan {
        Some(PostHookPlan::Armed) => PostHookDecision::Run,
        Some(PostHookPlan::NotArmed) => PostHookDecision::NotOwed,
        // Pre-pin Snapshot: armed iff its beforeSnapshot hooks ran.
        None if status.pre_completed_at.is_some() => PostHookDecision::Run,
        None => PostHookDecision::NotOwed,
    }
}
