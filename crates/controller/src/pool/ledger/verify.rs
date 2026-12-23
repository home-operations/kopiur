//! [`VerifyAdmissionLedger`]: the per-repository verification cap
//! (`spec.concurrency.maxConcurrentVerifyJobs`, issue #892) and its
//! oldest-due-first queue.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::reservation::{
    AdmissionGuard, Reservations, insert_reservation, lock_absorbing, lock_swept, reserved_counts,
};
use super::serialize::{PoolLockGuard, PoolLocks, PoolScope};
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
    /// The cell was admitted and its create failed for good
    /// ([`VerifySlotGuard::forfeit`]), so it rejoined at the BACK: it ranks
    /// behind every waiter that has not, whatever its `first_due`. Cleared
    /// only by leaving the queue (its Job is created, it withdraws, or it
    /// stops polling for [`VERIFY_WAITER_TTL`]).
    rejoined: bool,
}

impl Waiter {
    /// The queue order: cells that never forfeited first, oldest due slot
    /// first, ties broken by cell key.
    fn rank<'a>(&self, cell_key: &'a str) -> (bool, DateTime<Utc>, &'a str) {
        (self.rejoined, self.first_due, cell_key)
    }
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
    /// Create the verify Job now. Hold the guard until the create returns, and
    /// call [`VerifySlotGuard::created`] once it succeeded.
    Admit(VerifySlotGuard),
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
/// contracts: the guard releases on every exit that created no Job, a created
/// Job's reservation is kept until a LIST shows the Job (or
/// [`CREATED_RESERVATION_TTL`] passes), LIST and decision are one critical
/// section per repository ([`serialize`](Self::serialize), see [`PoolLocks`]),
/// and a failover starts empty (over-admit once, never under-admit). A reservation never counts against its own Job
/// key, so two reconciles of the same cell fall through to the idempotent
/// apply.
///
/// **Why a queue, keyed by cell.** Without one, a freed slot goes to whichever
/// cell happens to poll first, and a cell can lose that race indefinitely. So
/// every refused cell registers as a waiter, and a slot is granted only to a
/// cell with fewer earlier waiters than there are free slots: oldest first,
/// ties broken by cell key, and a cell whose create failed for good behind
/// all the others ([`VerifySlotGuard::forfeit`]). Waiters are keyed by the CELL (policy, repository,
/// member), never by the per-slot Job key: a cell's due slot moves on every
/// cron period until it verifies, and its tier can change while it waits. A
/// per-slot key would leave a stale, older entry behind on every such move,
/// and those entries would rank ahead of every live cell, the cell's own new
/// key included; on a cron shorter than [`VERIFY_WAITER_TTL`] one was always
/// alive, and no verify on the repository was ever admitted again. Waiters
/// that stop polling expire after [`VERIFY_WAITER_TTL`].
///
/// Reservations stay keyed by Job: they exist only from the admission until a
/// LIST shows the created Job (or the guard releases them, or
/// [`CREATED_RESERVATION_TTL`] passes), and so cannot outlive a slot change
/// for long.
///
/// A separate ledger rather than a [`PoolClass`]: verification is excluded
/// from the mover pool (see [`counts_toward_repo_pool`]), and sharing
/// reservations would let verifies occupy backup slots.
///
/// **Lock order**: the async pool lock ([`serialize`](Self::serialize), held
/// by the gate across LIST → admit), then `waiters`, then `reservations`. The
/// two `std` mutexes are taken only inside the synchronous
/// [`admit`](Self::admit), never across an `.await`. An [`AdmissionGuard`]'s
/// `Drop` takes only `reservations`, so the order can never invert.
#[derive(Debug, Clone, Default)]
pub struct VerifyAdmissionLedger {
    reservations: Arc<Mutex<Reservations>>,
    waiters: Arc<Mutex<Waiters>>,
    locks: PoolLocks,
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
        let scope = PoolScope::Pool(req.pool_key);
        let mut held = lock_swept(&self.reservations, &observed.seen, scope, now);
        forget_stale_waiters(&mut waiters, now);

        let live = observed.repo_live + reserved_counts(&held, req.pool_key, Some(req.job_key)).0;
        let queue = waiters.entry(req.pool_key.to_string()).or_default();
        let rank = register(queue, req.cell_key, req.due, now).rank(req.cell_key);
        let ahead = queue.iter().filter(|(key, w)| w.rank(key) < rank).count();
        if ahead >= cap.get().saturating_sub(live) {
            return VerifyVerdict::Queue { live, ahead };
        }
        let waiter = take_waiter(&mut waiters, req.pool_key, req.cell_key);
        VerifyVerdict::Admit(VerifySlotGuard {
            reservation: insert_reservation(
                &mut held,
                &self.reservations,
                req.pool_key,
                req.job_key,
            ),
            restore: waiter.map(|waiter| WaiterRestore {
                waiters: Arc::clone(&self.waiters),
                pool_key: req.pool_key.to_string(),
                cell_key: req.cell_key.to_string(),
                waiter,
            }),
        })
    }

    /// Wait for the lock that serializes this repository's observe → decide
    /// ([`PoolLocks`]). The gate holds the guard across its verify-Job LIST
    /// and the [`admit`](Self::admit) that judges it, and drops it before
    /// creating the Job. The verify cap is per repository only, so two
    /// repositories never wait on each other.
    pub async fn serialize(&self, pool_key: &str) -> PoolLockGuard {
        self.locks.lock(PoolScope::Pool(pool_key)).await
    }

    /// The pool-lock registry. Test-only.
    #[cfg(test)]
    pub(crate) fn locks_for_test(&self) -> &PoolLocks {
        &self.locks
    }

    /// Forget `cell_key`'s queue place: the cell stopped waiting (its verify
    /// is no longer due, or the policy's own sequencing holds it), so its old
    /// `first_due` must not keep ranking ahead of cells that ARE waiting and
    /// idle a free slot for up to [`VERIFY_WAITER_TTL`]. A no-op for a cell
    /// that is not queued.
    pub fn withdraw(&self, pool_key: &str, cell_key: &str) {
        take_waiter(&mut lock_absorbing(&self.waiters), pool_key, cell_key);
    }

    /// The queued cell keys of one pool, in key order. Test-only: production
    /// code reads the queue only through [`admit`](Self::admit).
    #[cfg(test)]
    pub(crate) fn waiting_cells_for_test(&self, pool_key: &str) -> Vec<String> {
        lock_absorbing(&self.waiters)
            .get(pool_key)
            .map(|q| q.keys().cloned().collect())
            .unwrap_or_default()
    }
}

/// An admitted verify cell's slot: the reservation, plus the cell's queue place
/// held aside until the Job exists.
///
/// RAII in both halves. UNLESS [`created`](Self::created) was called, dropping
/// the guard releases the reservation (as the pool ledgers' [`AdmissionGuard`]
/// does) and puts the cell's waiter entry back with its original `first_due`:
/// a create that failed TRANSIENTLY must not cost the cell its place, or a
/// later-due cell would overtake it on the retry. A create that failed for
/// good gives the place up through [`forfeit`](Self::forfeit).
#[derive(Debug)]
#[must_use = "call `created()` once the Job is applied, or `forfeit()` when the apply failed for good; dropping the guard otherwise restores the cell's queue place"]
pub struct VerifySlotGuard {
    // `Drop::drop` below runs, and releases the waiters lock, before
    // `reservation` drops and takes the reservations lock: the two locks are
    // never held together here, so the lock order cannot invert.
    /// The slot: released by its `Drop`, or kept for the created Job by
    /// [`created`](Self::created).
    reservation: AdmissionGuard,
    restore: Option<WaiterRestore>,
}

/// The queue place a [`VerifySlotGuard`] puts back if its create failed.
#[derive(Debug)]
struct WaiterRestore {
    waiters: Arc<Mutex<Waiters>>,
    pool_key: String,
    cell_key: String,
    waiter: Waiter,
}

impl VerifySlotGuard {
    /// The Job was applied: the cell is no longer waiting, so its queue place
    /// is discarded. The reservation is KEPT until a LIST shows the Job
    /// ([`AdmissionGuard::created`]): a cell whose LIST was issued before this
    /// create and answers after it sees no Job, and must still find the slot
    /// taken.
    pub fn created(mut self) {
        self.restore = None;
        self.reservation.created();
    }

    /// The create failed in a way a retry of the same object will repeat (the
    /// apiserver rejected the Job, RBAC denies it): the cell goes to the BACK
    /// of the queue. It stays registered, marked as rejoined, and ranks
    /// behind every cell that has not forfeited — the ones waiting now and
    /// the ones that queue later — so it is offered a slot only when none of
    /// them wants it (#892 final review).
    ///
    /// Merely dropping its place would not do that: the cell's next poll
    /// would register it again for the same due slot, at the head, and each
    /// freed slot would idle for a poll while it failed once more.
    ///
    /// Dropping the guard WITHOUT calling this keeps the place, which is right
    /// only for a failure a plain retry gets past: a lost create race, an
    /// overloaded or failing apiserver, a dead connection
    /// ([`Error::apply_retry_may_succeed`](crate::error::Error::apply_retry_may_succeed)).
    pub fn forfeit(mut self) {
        if let Some(restore) = self.restore.as_mut() {
            restore.waiter.rejoined = true;
        }
        // `Drop` puts the (now rejoined) waiter back.
    }
}

impl Drop for VerifySlotGuard {
    fn drop(&mut self) {
        let Some(r) = self.restore.take() else {
            return;
        };
        let mut waiters = lock_absorbing(&r.waiters);
        let entry = waiters
            .entry(r.pool_key)
            .or_default()
            .entry(r.cell_key)
            .or_insert(r.waiter);
        // The cell may have re-polled meanwhile; keep the earlier due slot,
        // and a forfeit is never undone by that poll.
        entry.first_due = entry.first_due.min(r.waiter.first_due);
        entry.rejoined |= r.waiter.rejoined;
    }
}

/// Record a poll of `cell_key`, keeping the due slot it FIRST queued for (the
/// earlier of the stored and the current one) and whether it rejoined after
/// a forfeit, and return the waiter as it now stands.
fn register(
    queue: &mut BTreeMap<String, Waiter>,
    cell_key: &str,
    due: DateTime<Utc>,
    now: Instant,
) -> Waiter {
    let waiter = queue.entry(cell_key.to_string()).or_insert(Waiter {
        first_due: due,
        last_seen: now,
        rejoined: false,
    });
    waiter.first_due = waiter.first_due.min(due);
    waiter.last_seen = now;
    *waiter
}

/// Remove `cell_key`'s waiter from `pool_key`'s queue and return it, pruning
/// the pool once its queue is empty so the map does not keep a key per
/// repository ever seen.
fn take_waiter(waiters: &mut Waiters, pool_key: &str, cell_key: &str) -> Option<Waiter> {
    let queue = waiters.get_mut(pool_key)?;
    let waiter = queue.remove(cell_key);
    if queue.is_empty() {
        waiters.remove(pool_key);
    }
    waiter
}

/// Drop waiters that have not polled within [`VERIFY_WAITER_TTL`], pruning
/// emptied pools so the map does not grow per repository ever seen.
fn forget_stale_waiters(waiters: &mut Waiters, now: Instant) {
    waiters.retain(|_, queue| {
        queue.retain(|_, w| now.saturating_duration_since(w.last_seen) <= VERIFY_WAITER_TTL);
        !queue.is_empty()
    });
}
