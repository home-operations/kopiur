//! [`VerifyAdmissionLedger`]: the per-repository verification cap
//! (`spec.concurrency.maxConcurrentVerifyJobs`, issue #892) and its
//! oldest-due-first queue.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::{
    AdmissionGuard, Reservations, insert_reservation, lock_absorbing, lock_swept, reserved_counts,
};
use crate::pool::observe::ObservedPool;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use crate::pool::*;

/// How long a queued verify cell keeps its place without polling again.
///
/// A queued cell re-polls on [`pool_wait_requeue`] (30–60s). 150s is more than
/// twice the slowest of those polls, so a cell that IS still waiting never
/// loses its place between two of its own polls, while a cell that stopped
/// waiting (its policy was deleted or suspended, its verification turned off,
/// or it is no longer due) is forgotten within a few minutes instead of
/// holding the queue forever.
pub const VERIFY_WAITER_TTL: Duration = Duration::from_secs(150);

/// One queued verify cell.
#[derive(Debug, Clone, Copy)]
struct Waiter {
    /// The due slot the cell FIRST queued for. Kept across the cell's slot
    /// and tier changes, so a cell whose due slot rolls forward while it waits
    /// keeps its place instead of going to the back of the queue.
    first_due: DateTime<Utc>,
    /// When the cell last polled; drives [`VERIFY_WAITER_TTL`].
    last_seen: Instant,
}

/// `pool key → cell key → waiter`. Sorted maps for a readable `Debug` dump.
type Waiters = BTreeMap<String, BTreeMap<String, Waiter>>;

/// One verify cell's admission request.
#[derive(Debug, Clone, Copy)]
pub struct VerifyRequest<'a> {
    /// The repository's verify-pool label value (the cap is per repository).
    pub pool_key: &'a str,
    /// The (policy, repository, member) cell, stable across the cell's slots
    /// and tiers: what the queue ranks.
    pub cell_key: &'a str,
    /// The [`job_key`] of the verify Job this poll would create: what the
    /// reservation is held under and swept by.
    pub job_key: &'a str,
    /// The slot the cell is due for now.
    pub due: DateTime<Utc>,
}

/// [`VerifyAdmissionLedger::admit`]'s answer.
#[derive(Debug)]
pub enum VerifyVerdict {
    /// Create the verify Job now. Hold the guard until the create returns.
    Admit(AdmissionGuard),
    /// Wait for a slot. The cell stays registered as a waiter; re-poll on
    /// [`pool_wait_requeue`].
    Queue {
        /// Effective live verifies against this repository: observed, plus
        /// other Jobs' outstanding reservations.
        live: usize,
        /// Waiters queued earlier that a free slot goes to first.
        ahead: usize,
    },
}

/// The [`AdmissionLedger`] pattern for verification mover Jobs, plus a queue.
///
/// **Why a cap.** Every `kopia snapshot verify` lists the whole repository
/// before it checks anything, so N policies verifying one repository are N
/// concurrent full listings of one backend. On a slow backend each extra
/// listing slows the others, which keeps more of them overlapping, until none
/// finishes (issue #892: 61 listings, 12h+). The cap bounds that.
///
/// **Why a ledger.** As with the mover pool, the LIST that counts live verify
/// Jobs and the apply that creates one are separated by the whole launch path,
/// so two cells reconciling together could both see a free slot. Decide and
/// reserve happen under ONE lock, and the reservation is an [`AdmissionGuard`]
/// held across the create. It shares the pool ledgers' machinery and
/// contracts: the guard releases on every exit, a Job the LIST can see sweeps
/// its reservation, and a failover starts empty (over-admit once, never
/// under-admit). A reservation never counts against its own Job key, so two
/// reconciles of the same cell fall through to the idempotent apply.
///
/// **Why a queue, keyed by cell.** Without one, a freed slot goes to whichever
/// cell happens to poll first, and a cell can lose that race indefinitely. So
/// every refused cell registers as a waiter, and a slot is granted only to a
/// cell with fewer earlier waiters than there are free slots: oldest first,
/// ties broken by cell key. Waiters are keyed by the CELL (policy, repository,
/// member), never by the per-slot Job key: a cell's due slot moves on every
/// cron period until it verifies, and its tier can change while it waits. A
/// per-slot key would leave a stale, older entry behind on every such move,
/// and those entries would rank ahead of every live cell, the cell's own new
/// key included; on a cron shorter than [`VERIFY_WAITER_TTL`] one was always
/// alive, and no verify on the repository was ever admitted again. Waiters
/// that stop polling expire after [`VERIFY_WAITER_TTL`].
///
/// Reservations stay keyed by Job: they exist only across one create, are
/// released by the guard or swept once the Job is visible, and so cannot
/// outlive a slot change.
///
/// A separate ledger rather than a [`PoolClass`]: verification is excluded
/// from the mover pool (see [`counts_toward_repo_pool`]), and sharing
/// reservations would let verifies occupy backup slots.
///
/// **Lock order**: `waiters`, then `reservations`. An [`AdmissionGuard`]'s
/// `Drop` takes only `reservations`, so the order can never invert.
#[derive(Debug, Clone, Default)]
pub struct VerifyAdmissionLedger {
    reservations: Arc<Mutex<Reservations>>,
    waiters: Arc<Mutex<Waiters>>,
}

impl VerifyAdmissionLedger {
    /// Decide, rank and reserve atomically.
    ///
    /// `observed.repo_live` counts LIVE verify Jobs of the request's
    /// repository and `observed.seen` names every Job the LIST returned. `now`
    /// is a parameter so tests can drive the waiter TTL.
    pub fn admit(
        &self,
        req: &VerifyRequest<'_>,
        observed: &ObservedPool,
        cap: NonZeroUsize,
        now: Instant,
    ) -> VerifyVerdict {
        let mut waiters = lock_absorbing(&self.waiters);
        let mut held = lock_swept(&self.reservations, &observed.seen);
        forget_stale_waiters(&mut waiters, now);

        let live = observed.repo_live + reserved_counts(&held, req.pool_key, Some(req.job_key)).0;
        let queue = waiters.entry(req.pool_key.to_string()).or_default();
        let rank = (register(queue, req.cell_key, req.due, now), req.cell_key);
        let ahead = queue
            .iter()
            .filter(|(key, w)| (w.first_due, key.as_str()) < rank)
            .count();
        if ahead >= cap.get().saturating_sub(live) {
            return VerifyVerdict::Queue { live, ahead };
        }
        queue.remove(req.cell_key);
        if queue.is_empty() {
            waiters.remove(req.pool_key);
        }
        VerifyVerdict::Admit(insert_reservation(
            &mut held,
            &self.reservations,
            req.pool_key,
            req.job_key,
        ))
    }
}

/// Record a poll of `cell_key`, keeping the due slot it FIRST queued for (the
/// earlier of the stored and the current one), and return that slot: the
/// cell's rank.
fn register(
    queue: &mut BTreeMap<String, Waiter>,
    cell_key: &str,
    due: DateTime<Utc>,
    now: Instant,
) -> DateTime<Utc> {
    let waiter = queue.entry(cell_key.to_string()).or_insert(Waiter {
        first_due: due,
        last_seen: now,
    });
    waiter.first_due = waiter.first_due.min(due);
    waiter.last_seen = now;
    waiter.first_due
}

/// Drop waiters that have not polled within [`VERIFY_WAITER_TTL`], pruning
/// emptied pools so the map does not grow per repository ever seen.
fn forget_stale_waiters(waiters: &mut Waiters, now: Instant) {
    waiters.retain(|_, queue| {
        queue.retain(|_, w| now.saturating_duration_since(w.last_seen) <= VERIFY_WAITER_TTL);
        !queue.is_empty()
    });
}
