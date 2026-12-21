//! [`VerifyAdmissionLedger`]: the per-repository verification cap
//! (`spec.concurrency.maxConcurrentVerifyJobs`, issue #892) and its
//! oldest-due-first queue.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::{AdmissionGuard, Reservations, insert_reservation, lock_reservations, sweep_observed};
use crate::pool::observe::ObservedPool;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use crate::pool::*;

/// How long a queued verify cell keeps its place without polling again.
///
/// A queued cell re-polls on [`pool_wait_requeue`] (30–60s). 150s is more than
/// twice the slowest of those polls, so a cell that IS still waiting never
/// loses its place between two of its own polls, while a cell that stopped
/// waiting (its policy was deleted, its verification turned off, or a newer
/// slot replaced the one it was waiting on) is forgotten within a few minutes
/// instead of holding the queue forever.
pub const VERIFY_WAITER_TTL: Duration = Duration::from_secs(150);

/// One queued verify cell: the slot it is due for and when it last polled.
#[derive(Debug, Clone, Copy)]
struct Waiter {
    due: DateTime<Utc>,
    last_seen: Instant,
}

/// `pool key → job key → waiter`. Sorted maps for a readable `Debug` dump.
type Waiters = BTreeMap<String, BTreeMap<String, Waiter>>;

/// [`VerifyAdmissionLedger::admit`]'s answer.
#[derive(Debug)]
pub enum VerifyVerdict {
    /// Create the verify Job now. Hold the guard until the create returns.
    Admit(AdmissionGuard),
    /// Wait for a slot. The cell stays registered as a waiter; re-poll on
    /// [`pool_wait_requeue`].
    Queue {
        /// Effective live verifies against this repository: observed, plus
        /// other cells' outstanding reservations.
        live: usize,
        /// Waiters with an older due slot that a free slot goes to first.
        ahead: usize,
    },
}

/// Take a lock, recovering from poison. The guarded maps hold plain strings
/// and timestamps with no invariant a panicking holder could break, and a
/// ledger that refused every admission after one panic would stop every
/// verification for good.
fn lock_absorbing<T>(inner: &Mutex<T>) -> MutexGuard<'_, T> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
/// held across the create. It inherits the pool ledger's contracts: the guard
/// releases on every exit, a Job the LIST can see sweeps its reservation, and
/// a failover starts empty (over-admit once, never under-admit). A reservation
/// never counts against its own Job key, so two reconciles of the same cell
/// fall through to the idempotent apply instead of queueing behind each other.
///
/// **Why a queue.** Without one, a freed slot goes to whichever cell happens
/// to poll first, and a cell can lose that race indefinitely. So every cell
/// that is refused registers as a waiter with its due slot, and a free slot is
/// granted only to a cell with fewer older waiters than there are free slots:
/// oldest due first, ties broken by Job key. Waiters that stop polling expire
/// after [`VERIFY_WAITER_TTL`].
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
    /// `pool_key` is the repository's verify-pool label value, `job_key` the
    /// [`job_key`] of the verify Job this cell would create, and `due` the
    /// slot it is due for. `observed.repo_live` counts LIVE verify Jobs of this
    /// repository and `observed.seen` names every one the LIST returned. `now`
    /// is a parameter so tests can drive the waiter TTL.
    pub fn admit(
        &self,
        pool_key: &str,
        job_key: &str,
        due: DateTime<Utc>,
        observed: &ObservedPool,
        cap: NonZeroUsize,
        now: Instant,
    ) -> VerifyVerdict {
        let mut waiters = lock_absorbing(&self.waiters);
        let mut held = lock_reservations(&self.reservations);
        sweep_observed(&mut held, &observed.seen);
        forget_stale_waiters(&mut waiters, &observed.seen, now);

        let others = held
            .get(pool_key)
            .map_or(0, |pool| pool.iter().filter(|k| *k != job_key).count());
        let live = observed.repo_live + others;
        let free = cap.get().saturating_sub(live);

        let queue = waiters.entry(pool_key.to_string()).or_default();
        queue.insert(
            job_key.to_string(),
            Waiter {
                due,
                last_seen: now,
            },
        );
        let ahead = queue
            .iter()
            .filter(|(key, w)| (w.due, key.as_str()) < (due, job_key))
            .count();
        if ahead >= free {
            return VerifyVerdict::Queue { live, ahead };
        }
        queue.remove(job_key);
        if queue.is_empty() {
            waiters.remove(pool_key);
        }
        VerifyVerdict::Admit(insert_reservation(
            &mut held,
            &self.reservations,
            pool_key,
            job_key,
        ))
    }
}

/// Drop waiters that have not polled within [`VERIFY_WAITER_TTL`], and waiters
/// whose Job the LIST already sees (it was created, so the cell is no longer
/// waiting). Prunes emptied pools so the map does not grow per repository ever
/// seen.
fn forget_stale_waiters(
    waiters: &mut Waiters,
    seen: &std::collections::BTreeSet<String>,
    now: Instant,
) {
    waiters.retain(|_, queue| {
        queue.retain(|key, w| {
            now.saturating_duration_since(w.last_seen) <= VERIFY_WAITER_TTL && !seen.contains(key)
        });
        !queue.is_empty()
    });
}
