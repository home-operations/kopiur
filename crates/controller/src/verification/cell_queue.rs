//! The verify step's public entry point and its link to the verify queue
//! (#892): every cell that comes out `Held` or `NotDue` withdraws its queue
//! place, in one place.

use chrono::{DateTime, Utc};
use kopiur_api::SnapshotPolicy;
use kube::ResourceExt;

use crate::context::Context;
use crate::error::Result;
use crate::io;

use super::{
    VerifyCellOutcome, VerifyStepResult, VerifyTarget, verify_cell, verify_cell_key,
    verify_name_key, verify_pool_key, verify_site,
};

/// The verification scheduling step, called by the `SnapshotPolicy` reconciler
/// (after it has confirmed the policy is non-suspended and this target's
/// repository is Ready) — once per (READY repository x verification member)
/// cell.
///
/// `deep_hold` is the sequential-deep guard: `true` once another member's deep
/// Job is in flight this reconcile, which defers this cell's deep tier (see
/// [`VerifyStepResult::deep_active`]).
///
/// `has_discovered` is the #168 escape-hatch probe result, hoisted to
/// per-TARGET by the caller so the LIST is not repeated per member.
pub async fn verify_step(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    namespace: &str,
    has_discovered: bool,
    deep_hold: bool,
) -> Result<VerifyStepResult> {
    verify_step_at(
        config,
        ctx,
        target,
        namespace,
        has_discovered,
        deep_hold,
        Utc::now(),
    )
    .await
}

/// [`verify_step`] at an explicit `now`, so a test can poll one cell across
/// several slots against one ledger.
///
/// #892: a cell that comes out `Held` or `NotDue` is not waiting for a verify
/// slot any more, so its queue place is withdrawn here, in ONE place for every
/// path that produces those outcomes. Left behind, its old place would rank
/// ahead of the cells that ARE waiting and could idle a free slot for up to
/// the waiter TTL.
pub(super) async fn verify_step_at(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    namespace: &str,
    has_discovered: bool,
    deep_hold: bool,
    now: DateTime<Utc>,
) -> Result<VerifyStepResult> {
    let out = verify_cell(
        config,
        ctx,
        target,
        namespace,
        (has_discovered, deep_hold),
        now,
    )
    .await?;
    match out.outcome {
        VerifyCellOutcome::Held | VerifyCellOutcome::NotDue => {
            withdraw_from_verify_queue(ctx, config, target, namespace);
        }
        VerifyCellOutcome::Unconfigured
        | VerifyCellOutcome::Running
        | VerifyCellOutcome::Finished
        | VerifyCellOutcome::Spawned
        | VerifyCellOutcome::Queued { .. } => {}
    }
    Ok(out)
}

/// Drop this cell's verify-queue place. Nothing to do on an uncapped
/// repository (the ledger is never touched there) or on a site that cannot
/// run verification at all (such a cell never queued).
fn withdraw_from_verify_queue(
    ctx: &Context,
    config: &SnapshotPolicy,
    target: &VerifyTarget<'_>,
    namespace: &str,
) {
    let capped =
        kopiur_api::consts::effective_max_concurrent_verify_jobs(target.repo.concurrency.as_ref())
            .is_some();
    if !capped {
        return;
    }
    match verify_site(ctx, target.repo) {
        Ok(site) => {
            let cell_key = cell_key_for(&site, namespace, &config.name_any(), target);
            ctx.verify_admissions
                .withdraw(&verify_pool_key(target.repo), &cell_key);
        }
        // No site, so no cell key to withdraw. Such a cell cannot have queued
        // under THIS site (the step fails on the same call before it asks for
        // a slot); a place left from before the site became unusable expires
        // by the waiter TTL.
        Err(err) => tracing::debug!(
            policy = %config.name_any(),
            %namespace,
            error = %err,
            "verify queue: no job site for this repository, so no queue place to withdraw"
        ),
    }
}

/// The verify-queue identity of `target`'s cell: [`verify_cell_key`] over the
/// same Job namespace, policy segment, repo tag and member tag the cell's Job
/// names use.
pub(super) fn cell_key_for(
    site: &io::RepoJobSite,
    namespace: &str,
    policy_name: &str,
    target: &VerifyTarget<'_>,
) -> String {
    verify_cell_key(
        site.namespace(namespace),
        &verify_name_key(site, namespace, policy_name),
        target
            .repo_key
            .as_deref()
            .map(crate::naming::repo_tag6)
            .as_deref(),
        target.member_tag,
    )
}

/// Apply a prepared verify Job under its slot, then settle the slot by how
/// the apply ended (#892):
///
/// - applied: the queue place is spent ([`VerifySlotGuard::created`]);
/// - failed in a way a plain retry gets past (a lost create race, an
///   overloaded or failing apiserver, a dead connection): the guard drops and
///   puts the cell's place back, so a later-due cell cannot overtake it;
/// - failed for good (the apiserver rejected the Job, RBAC denies it): the
///   place is forfeited, and the cell rejoins the queue at the back, behind
///   every cell that has not, instead of being admitted first and failing
///   again on every poll.
///
/// `slot` is `None` on an uncapped repository, which has no queue.
///
/// [`VerifySlotGuard::created`]: crate::pool::VerifySlotGuard::created
pub(super) async fn apply_under_slot(
    ctx: &Context,
    job_ns: &str,
    job_name: &str,
    prepared: &super::PreparedVerifyJob,
    slot: Option<crate::pool::VerifySlotGuard>,
) -> Result<()> {
    let applied = super::apply_verify_job(ctx, job_ns, job_name, prepared).await;
    match (&applied, slot) {
        (_, None) => {}
        (Ok(()), Some(guard)) => guard.created(),
        (Err(err), Some(guard)) if err.apply_retry_may_succeed() => drop(guard),
        (Err(_), Some(guard)) => guard.forfeit(),
    }
    applied
}
