//! Serializing observe → decide per pool: the async lock every gate holds
//! across its Job LIST and the ledger admission that judges it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::sync::OwnedMutexGuard;

use super::reservation::lock_absorbing;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use crate::pool::*;

/// The key every admission of one ledger shares when a CLUSTER-WIDE cap is in
/// force. `*` is not a valid label value, so it cannot collide with a pool key.
const ALL_POOLS_KEY: &str = "*";

/// Which admissions one admission must be serialized with, and therefore whose
/// reservations its LIST may retire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolScope<'a> {
    /// Only this pool's (a repository's). The decision reads this pool's
    /// reservations alone, so it needs to exclude only this pool's other
    /// admissions, and it retires only this pool's reservations.
    Pool(&'a str),
    /// Every pool's: a cluster-wide cap is set, the decision reads every
    /// pool's reservations, so every admission of the ledger is serialized
    /// and any reservation may be retired.
    AllPools,
}

impl<'a> PoolScope<'a> {
    /// The scope for a pool whose ledger has a cluster-wide cap (`global`)
    /// or not. A cluster-wide cap is a process-wide setting, so every
    /// admission of one ledger computes the same answer and they all meet on
    /// the same lock.
    pub fn of(pool_key: &'a str, global: bool) -> Self {
        if global {
            Self::AllPools
        } else {
            Self::Pool(pool_key)
        }
    }

    fn lock_key(self) -> &'a str {
        match self {
            Self::Pool(key) => key,
            Self::AllPools => ALL_POOLS_KEY,
        }
    }

    /// Whether a reservation held under `pool_key` is this scope's to retire.
    pub(super) fn covers(self, pool_key: &str) -> bool {
        match self {
            Self::Pool(key) => key == pool_key,
            Self::AllPools => true,
        }
    }
}

/// `lock key → that key's async mutex`. An entry exists only while an
/// admission holds or awaits it ([`PoolLockGuard`]'s `Drop` prunes it).
type Registry = BTreeMap<String, Arc<tokio::sync::Mutex<()>>>;

/// One async lock per pool: what makes a gate's **LIST → ledger admission**
/// a critical section.
///
/// **The hole it closes.** A created Job keeps its reservation until a LIST
/// shows the Job ([`AdmissionGuard::created`]). That alone is not enough,
/// because the LIST that retires the reservation and the LIST that needed it
/// can be different ones. With a cap of 1:
///
/// 1. B issues its LIST (no Jobs yet); the response is slow.
/// 2. A admits and creates its Job; its reservation is now `Created`.
/// 3. C issues a fresh LIST, which shows A's Job, and C's admission retires
///    A's reservation — correctly, for C.
/// 4. B's response arrives. It predates A's Job, and A's reservation is gone:
///    B admits a second Job.
///
/// A newer observation blinded an older one that was still in flight.
///
/// **Why the lock closes it.** Every gate takes this lock before it issues its
/// LIST and holds it until the ledger has decided, and a reservation is
/// retired because a Job was *seen* only inside such a section. Take any two
/// sections of one pool, B's and C's, where C's LIST showed A's Job and retired
/// A's reservation. They do not overlap, so either:
///
/// - C's section ended before B's began. A's Job existed when C's LIST was
///   served, so it existed before B's LIST was issued, and B's quorum LIST
///   shows it (or the Job is already gone and occupies nothing); or
/// - B's section ended before C's began, and B decided with A's reservation
///   still in the ledger.
///
/// Either way B counts A. The lock is released when the gate returns — BEFORE
/// the Job is created — so the launch path is not serialized; the reservation
/// covers that window, as before.
///
/// **Scope.** A ledger whose decision reads every pool's reservations (a
/// cluster-wide cap) serializes all its admissions ([`PoolScope::AllPools`]);
/// otherwise two repositories never wait on each other, and an admission
/// retires only its own pool's reservations ([`PoolScope::Pool`]) — retiring
/// another pool's would blind that pool's in-flight LIST, which this lock
/// does not hold back.
///
/// **Locking rules.** The async pool lock is always taken FIRST and no gate
/// takes two of them. The ledgers' `std::sync::Mutex`es are taken only inside
/// the synchronous admission, under the pool lock, and never across an
/// `.await`; the registry's own mutex is held only to look an entry up or
/// prune it. So no cycle exists and no blocking lock spans a suspension point.
#[derive(Debug, Clone, Default)]
pub struct PoolLocks {
    registry: Arc<Mutex<Registry>>,
}

impl PoolLocks {
    /// Wait for `scope`'s lock. Hold the guard across the Job LIST and the
    /// ledger admission that judges it, and drop it before creating the Job.
    pub async fn lock(&self, scope: PoolScope<'_>) -> PoolLockGuard {
        let key = scope.lock_key();
        // The registry lock is released at the end of this statement, before
        // the await below.
        let mutex = Arc::clone(
            lock_absorbing(&self.registry)
                .entry(key.to_string())
                .or_default(),
        );
        // A dropped (cancelled) waiter lets go of its `Arc`; the entry is
        // pruned by whichever guard drops last.
        let held = mutex.lock_owned().await;
        PoolLockGuard {
            registry: Arc::clone(&self.registry),
            key: key.to_string(),
            held: Some(held),
        }
    }

    /// How many lock entries exist. Test-only: proves idle entries are pruned.
    #[cfg(test)]
    pub(crate) fn entries_for_test(&self) -> usize {
        lock_absorbing(&self.registry).len()
    }
}

/// A held pool lock ([`PoolLocks::lock`]). Dropping it releases the pool and,
/// when nothing else holds or awaits the same key, removes the registry entry,
/// so the registry never grows past the admissions in flight.
#[derive(Debug)]
#[must_use = "hold this across the Job LIST and the ledger admission; dropping it releases the pool"]
pub struct PoolLockGuard {
    registry: Arc<Mutex<Registry>>,
    key: String,
    held: Option<OwnedMutexGuard<()>>,
}

impl Drop for PoolLockGuard {
    fn drop(&mut self) {
        let mut registry = lock_absorbing(&self.registry);
        // Release the pool first: the owned guard holds one `Arc` of the
        // mutex, and the count below must not include it.
        self.held = None;
        // Under the registry lock nobody can take a new handle, so a count of
        // one is the registry's own: no holder, no waiter.
        if registry
            .get(&self.key)
            .is_some_and(|mutex| Arc::strong_count(mutex) == 1)
        {
            registry.remove(&self.key);
        }
    }
}
