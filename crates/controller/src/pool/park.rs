//! The reconciler-facing composition: [`admit_or_park`] / [`reserve_slot`],
//! and the slot-wait condition messages and requeue cadence.

use kopiur_api::common::RepositoryRef;

use super::ledger::{AdmissionGuard, LedgerVerdict};
use super::observe::observe_live_pool;
use super::verdict::{PoolCaps, PoolClass};
use crate::context::Context;
use crate::error::Result;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// The composed gate step: LIST the pool, then decide-and-reserve under the
/// ledger's lock.
///
/// The two halves are one function because separating them is exactly the bug
/// this closes — a caller that observed, then did something else, then decided,
/// would reopen the window. Every pooled gate goes through here.
///
/// **The uncapped default touches neither the apiserver nor the lock.** Both
/// caps `None` short-circuits to `Admit { reservation: None }` before the LIST,
/// so an install that never asked for a cap pays one branch.
///
/// **The LIST and the decision are one critical section** — per repository,
/// or across every repository when the cluster-wide cap is set
/// ([`AdmissionLedger::serialize`], [`PoolLocks`]). The lock is released when
/// this returns, before the caller creates the Job; the reservation covers
/// that window. The uncapped path above takes no lock.
///
/// **INVARIANT: the LIST inside [`observe_live_pool`] must be a quorum read**
/// (no `resourceVersion`/`.at("0")`/`version_match`). [`AdmissionLedger::admit`]
/// keeps a created Job's reservation until the Job shows up in
/// `observed.seen`, with a bounded expiry ([`CREATED_RESERVATION_TTL`]) sized
/// for a LIST that was merely in flight across the create. If that LIST could
/// serve an arbitrarily stale watch-cache view, the reservation could expire
/// while the Job stays invisible to the next caller's count — undercounting
/// the pool and reopening the admission race this ledger closed.
pub async fn admit_or_park(
    ctx: &Context,
    pool_key: &str,
    job_key: &str,
    class: PoolClass,
    caps: PoolCaps,
) -> Result<LedgerVerdict> {
    if caps.is_uncapped() {
        return Ok(LedgerVerdict::Admit { reservation: None });
    }
    // Held across LIST → admit, released on return: before the caller creates
    // the Job (see `PoolLocks` for why a newer LIST must not overtake this one).
    let _serialized = ctx.pool_admissions.serialize(pool_key, caps).await;
    let observed = observe_live_pool(ctx, pool_key, caps).await?;
    Ok(ctx
        .pool_admissions
        .admit(pool_key, job_key, &observed, class, caps))
}

/// The gate step for [`PoolClass::Restore`]: LIST the pool, then take a
/// reservation under the ledger's lock. **Never parks** — there is no verdict.
///
/// A restore is a recovery in progress, so it is admitted at and over every cap;
/// what it is NOT is invisible. Its slot is occupied from the instant this
/// returns, so a `Snapshot` or replication reconciling concurrently counts the
/// restore even though its Job does not exist yet. Without that, a restore and a
/// backup arriving together at a `maxConcurrentJobs: 1` repository both LIST an
/// empty pool and both launch — the same first-instant window
/// [`AdmissionLedger`] closed for the parkable classes.
///
/// Returns `Option` for one reason only: **the uncapped default touches neither
/// the apiserver nor the lock**, exactly as [`admit_or_park`] does. `None` is
/// "there was no budget to take a slot from", never "this restore was held".
///
/// `job_key` MUST be [`job_key`] over the namespace and the name of the Job this
/// run actually applies — the direct restore's (`{restore}`) or the populator's
/// (`{restore}-populate`). The sweep matches reservations against
/// [`ObservedPool::seen`] by that key, so a mismatched one is a reservation only
/// the guard's `Drop` (or, once the Job is created,
/// [`CREATED_RESERVATION_TTL`]) can clear. Call [`AdmissionGuard::created`] on
/// the returned guard once the Job is applied.
///
/// **INVARIANT: the LIST inside [`observe_live_pool`] must be a quorum read** —
/// see [`admit_or_park`], which this shares the reservation-release story with.
pub async fn reserve_slot(
    ctx: &Context,
    pool_key: &str,
    job_key: &str,
    caps: PoolCaps,
) -> Result<Option<AdmissionGuard>> {
    if caps.is_uncapped() {
        return Ok(None);
    }
    // A restore never waits for a SLOT, but its LIST retires reservations
    // like any other, so it is serialized with the pool's other admissions.
    let _serialized = ctx.pool_admissions.serialize(pool_key, caps).await;
    let observed = observe_live_pool(ctx, pool_key, caps).await?;
    Ok(Some(
        ctx.pool_admissions
            .reserve(pool_key, job_key, &observed, caps),
    ))
}

/// Whether `RepositorySlotAvailable` is present AND `False` on a run's status —
/// i.e. a park is currently standing and must be healed on admission.
///
/// "Only if PRESENT" is the load-bearing half, and it is why this is a
/// three-state question rather than a boolean: a run that was never parked must
/// not GROW a condition it never had, or every backup in every install that
/// never asked for a cap would gain a status field (and a `resourceVersion`
/// bump, and a GitOps diff). The `clear_source_pvc_gate_if_parked` discipline.
///
/// One definition, shared by the `Snapshot` gate and both replication gates: two
/// spellings of "is this parked?" could drift, and the one that drifted would
/// silently stop healing — leaving a launched run permanently reporting that it
/// is queued.
pub fn slot_gate_is_false(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> bool {
    conditions.iter().any(|c| {
        c.type_ == kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION && c.status == "False"
    })
}

/// How a repository is NAMED in a pool message: `namespace/name` for a
/// namespaced `Repository`, bare `name` for a cluster-scoped one.
///
/// The namespace is not decoration — two `Repository`s of one name in different
/// namespaces are different pools with different caps, so a message that dropped
/// it would send the reader to the wrong object.
pub fn repo_display(r: &RepositoryRef) -> String {
    match &r.namespace {
        Some(ns) => format!("{ns}/{}", r.name),
        None => r.name.clone(),
    }
}

/// The user-facing park message: which repository is saturated, by how much, and
/// the one thing people always ask next — whether a restore is stuck behind it.
///
/// Deliberately free of timestamps, attempt counters and Job names: this string
/// lands in a status condition that is re-written on every parked pass, so
/// anything volatile in it would bump `resourceVersion`, re-trigger the primary
/// watch and hot-loop the reconciler. The global clause is omitted entirely when
/// no global cap is set, rather than rendered as "unlimited" noise.
pub fn waiting_for_slot_message(
    repo_kind: &str,
    repo: &str,
    repo_live: usize,
    global_live: usize,
    caps: PoolCaps,
) -> String {
    let cap = match caps.repo {
        Some(c) => c.get().to_string(),
        // Parked on the global backstop alone: the repository itself is
        // uncapped, so quoting a per-repo denominator would be a lie.
        None => "unlimited".to_string(),
    };
    let global = match caps.global {
        Some(g) => format!(" (global {global_live}/{})", g.get()),
        None => String::new(),
    };
    format!(
        "waiting for a mover slot on {repo_kind} {repo}: {repo_live}/{cap} jobs running{global}; \
         restores are never held"
    )
}

/// Base wait before a parked run re-checks its repository's pool.
///
/// 30s matches the cadence a launched backup polls its Job at, so a freed slot
/// is picked up about as fast as it is released, without a busy loop against the
/// apiserver for a queue that may be minutes long.
///
/// This timer is the ONLY wake-up a parked run gets. A finishing mover Job is
/// owned by the CR that launched it, so its terminal event re-triggers only that
/// CR's reconcile — nothing pushes the runs QUEUED BEHIND it awake. Expect up to
/// [`pool_wait_requeue`]'s window of latency between a slot freeing and the next
/// run taking it.
pub const POOL_WAIT_REQUEUE: std::time::Duration = std::time::Duration::from_secs(30);

/// The parked-run requeue: [`POOL_WAIT_REQUEUE`] plus a deterministic per-object
/// offset over the same window, so `[30s, 60s)`.
///
/// **No RNG**, by the repo's croner-`H` convention: the offset is a hash of
/// `{kind}/{namespace}/{name}`, identical across restarts and across HA
/// replicas. Two things need that. A queue is by definition a set of objects
/// that all became eligible at once, so a flat requeue would re-synchronize the
/// whole queue into one 30s thundering herd against the apiserver every cycle.
/// And a leader failover must not reshuffle who wakes when — with a hash, the
/// new leader computes the same schedule the old one was running.
pub fn pool_wait_requeue(kind: &str, namespace: Option<&str>, name: &str) -> std::time::Duration {
    let seed = format!("{kind}/{}/{name}", namespace.unwrap_or(""));
    // slot_start_unix = 0: there is no schedule slot here, the seed alone
    // spreads objects — the `jittered_transient_requeue` shape.
    POOL_WAIT_REQUEUE + kopiur_api::jitter_offset(&seed, 0, POOL_WAIT_REQUEUE)
}

/// The message for the `True`/`SlotAcquired` heal written when a previously
/// parked run is admitted. Static (no counts): it is terminal for the park
/// episode, and a count in it would churn on every re-admission.
pub fn slot_acquired_message(repo_kind: &str, repo: &str) -> String {
    format!("holding a mover slot on {repo_kind} {repo}")
}
