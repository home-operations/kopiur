//! The reservation primitives every admission ledger shares: the reservation
//! map and its two states, the [`AdmissionGuard`] that releases or converts a
//! reservation, and the sweep that retires one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(doc)]
use super::serialize::PoolLocks;
use super::serialize::PoolScope;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use crate::pool::*;

/// How long a reservation whose Job WAS created is kept when no LIST ever shows
/// that Job.
///
/// A created reservation is normally retired by the first LIST that sees its
/// Job (`sweep`, below). This is the backstop for a Job that is gone before any
/// LIST saw it (deleted by hand, or finished and reaped by its TTL while
/// nothing else was being admitted): without it that reservation would hold a
/// slot until the operator restarted.
///
/// The bound has two sides:
///
/// - **Not shorter than a LIST can be in flight.** The reservation exists to
///   cover a LIST that was issued BEFORE the create and answers AFTER it. Such
///   a request cannot outlive the shared kube client's read timeout
///   ([`KUBE_CLIENT_READ_TIMEOUT`](crate::config::KUBE_CLIENT_READ_TIMEOUT),
///   305s; asserted below), so past this bound every LIST still to arrive was
///   issued after the Job existed and, being a quorum read, would have shown
///   it.
/// - **Short, because while it lasts a vanished Job still occupies its slot.**
///   Six minutes of one slot held, in the rare case the Job disappeared unseen,
///   is the whole cost.
pub const CREATED_RESERVATION_TTL: Duration = Duration::from_secs(360);

const _: () = assert!(
    CREATED_RESERVATION_TTL.as_secs() > crate::config::KUBE_CLIENT_READ_TIMEOUT.as_secs(),
    "a created reservation must outlive any LIST issued before its Job existed"
);

/// Where a reservation is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReservationState {
    /// Admitted, Job not created yet. Owned by a live [`AdmissionGuard`], whose
    /// `Drop` releases it; never expires, however long the launch path takes.
    Launching,
    /// The Job was created ([`AdmissionGuard::created`]) but no LIST has shown
    /// it yet. Retired by the first LIST that sees the Job, or after
    /// [`CREATED_RESERVATION_TTL`].
    Created {
        /// When the create returned.
        at: Instant,
    },
}

/// Reservations, `pool key → {namespace}/{name} of each Job promised or created
/// but not yet observed → its state`. Sorted maps rather than hash maps because
/// the contents are tiny (one entry per in-flight admission) and a stable
/// ordering makes a `Debug` dump of a failing test readable.
pub(super) type Reservations = BTreeMap<String, BTreeMap<String, ReservationState>>;

/// Take a ledger lock, recovering from a poisoned mutex.
///
/// A poisoned lock here means some reconcile panicked while holding it. Every
/// guarded value (the reservation maps, the verify waiter queue) is plain
/// strings and timestamps with no broken invariant to inherit, and refusing to
/// admit anything ever again would be a far worse failure than carrying on, so
/// the poison is deliberately absorbed.
pub(super) fn lock_absorbing<T>(inner: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A held pool reservation.
///
/// Two ways out, and the difference is the point:
///
/// - **The Job was created**: call [`created`](Self::created). The reservation
///   STAYS, converted to "created, awaiting observation", until a LIST shows
///   the Job (or [`CREATED_RESERVATION_TTL`] passes). Releasing it on the
///   create instead would reopen the race the ledger closes: a concurrent
///   reconcile whose LIST was issued before the create and answered after it
///   would see neither the Job nor a reservation, and start a second Job.
/// - **Anything else** (the apply failed, a mid-path error, an early return, an
///   unwinding panic): `Drop` releases the reservation at once, because no Job
///   exists to occupy the slot.
///
/// RAII rather than an explicit release call because the launch path has many
/// exits (a `?` on any of a dozen awaits, an early `return` on a missing
/// dependency, a panic) and each one must release. A forgotten release would
/// park the repository until the operator restarted.
#[derive(Debug)]
#[must_use = "hold this guard from the admission until the Job's create returns, and call \
              `created()` once it succeeded; dropping it otherwise releases the slot"]
pub struct AdmissionGuard {
    inner: Arc<Mutex<Reservations>>,
    pool_key: String,
    job_key: String,
}

impl AdmissionGuard {
    /// The Job this reservation was taken for now exists: keep the slot
    /// reserved until a LIST shows the Job, instead of releasing it when the
    /// guard drops.
    ///
    /// Call it as soon as the create (or idempotent apply) returned `Ok`,
    /// before any later fallible step: a status patch that fails after the
    /// create must not release a slot a running Job occupies.
    ///
    /// A no-op when the reservation is already gone. That means a LIST saw the
    /// Job between the create and this call and swept the reservation, so the
    /// LIST is counting the Job; putting the reservation back would count it
    /// twice.
    pub fn created(&self) {
        let mut held = lock_absorbing(&self.inner);
        if let Some(state) = held
            .get_mut(&self.pool_key)
            .and_then(|pool| pool.get_mut(&self.job_key))
        {
            *state = ReservationState::Created { at: Instant::now() };
        }
    }
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let mut held = lock_absorbing(&self.inner);
        let Some(pool) = held.get_mut(&self.pool_key) else {
            return;
        };
        // Only a reservation still being launched is this guard's to release.
        // A `Created` one belongs to the Job now — and may have been converted
        // by a SIBLING reconcile of the same run that won the create, whose
        // reservation this guard (the loser of a 409) must not take with it.
        if pool.get(&self.job_key) == Some(&ReservationState::Launching) {
            pool.remove(&self.job_key);
        }
        // Prune the empty map so an install with many repositories does not
        // accumulate one entry per pool key it has ever admitted from.
        if pool.is_empty() {
            held.remove(&self.pool_key);
        }
    }
}

/// Take the ledger lock and [`sweep`] it: the first step of every admission, in
/// every ledger, so none can decide against a promise its Job has already
/// superseded.
pub(super) fn lock_swept<'a>(
    inner: &'a Mutex<Reservations>,
    seen: &BTreeSet<String>,
    scope: PoolScope<'_>,
    now: Instant,
) -> std::sync::MutexGuard<'a, Reservations> {
    let mut held = lock_absorbing(inner);
    sweep(&mut held, seen, scope, now);
    held
}

/// Outstanding reservations `(in pool_key, across every pool)`, not counting
/// `except`'s. Both states count: a Job being launched and a Job created but
/// not yet visible to a LIST each occupy a slot the observation cannot show.
///
/// `except` is the own-key exclusion the delete and verify ledgers apply: two
/// reconciles of the SAME run derive the same deterministic Job name, and the
/// second must fall through to the create's dedup rather than wait behind its
/// own sibling. The mover pool passes `None` and counts every reservation, its
/// long-standing behavior.
pub(super) fn reserved_counts(
    held: &Reservations,
    pool_key: &str,
    except: Option<&str>,
) -> (usize, usize) {
    let count = |pool: &BTreeMap<String, ReservationState>| {
        pool.keys()
            .filter(|k| except.is_none_or(|own| k.as_str() != own))
            .count()
    };
    let in_pool = held.get(pool_key).map_or(0, count);
    (in_pool, held.values().map(count).sum())
}

/// Record one reservation and hand back the guard that releases it.
///
/// The single spelling of "take a slot", shared by every ledger. Two spellings
/// could drift on the key, and a drifted key is a reservation the sweep can
/// never match — held until its guard drops, and invisible to the dedupe in
/// between.
///
/// A key already reserved keeps its state: re-reserving a run whose Job a
/// sibling reconcile already created must not turn that `Created` reservation
/// back into one this guard's `Drop` would release.
///
/// Takes the already-held lock, so the caller's decide-and-reserve stays under
/// ONE lock acquisition.
pub(super) fn insert_reservation(
    held: &mut Reservations,
    inner: &Arc<Mutex<Reservations>>,
    pool_key: &str,
    job_key: &str,
) -> AdmissionGuard {
    held.entry(pool_key.to_string())
        .or_default()
        .entry(job_key.to_string())
        .or_insert(ReservationState::Launching);
    AdmissionGuard {
        inner: Arc::clone(inner),
        pool_key: pool_key.to_string(),
        job_key: job_key.to_string(),
    }
}

/// Retire every reservation that no longer stands for an unseen Job:
///
/// - one IN `scope` whose Job the LIST can now SEE. A reservation is a promise that a Job
///   exists or is about to; once a LIST shows it, the observation counts it
///   and the promise is spent. Sweeping on the Job's existence — not its
///   liveness — is deliberate: a Job already terminal (or TTL-suspended) means
///   the run it stood for is over, so its reservation is stale either way.
///   This is the ONLY way a created Job's reservation is normally released.
///   It is limited to `scope` — the pools whose admissions the caller's
///   [`PoolLocks`] lock excludes — because retiring a reservation is only safe
///   against LISTs that cannot still be in flight (see [`PoolLocks`]). A seen
///   Job in another pool keeps its reservation until that pool's own
///   admission, or the expiry, retires it.
/// - a `Created` one, in any pool, older than [`CREATED_RESERVATION_TTL`]: its
///   Job vanished before any LIST showed it.
///
/// A `Launching` reservation is never expired here; its guard releases it.
pub(super) fn sweep(
    held: &mut Reservations,
    seen: &BTreeSet<String>,
    scope: PoolScope<'_>,
    now: Instant,
) {
    held.retain(|pool_key, pool| {
        let in_scope = scope.covers(pool_key);
        pool.retain(|job, state| {
            if in_scope && seen.contains(job) {
                return false;
            }
            match state {
                ReservationState::Launching => true,
                ReservationState::Created { at } => {
                    now.saturating_duration_since(*at) <= CREATED_RESERVATION_TTL
                }
            }
        });
        !pool.is_empty()
    });
}

/// Release every `Created` reservation whose Job is in `finished`, in any
/// pool: the Job no longer occupies a slot. A `Launching` one is left to its
/// guard.
pub(super) fn release_created(held: &mut Reservations, finished: &BTreeSet<String>) {
    held.retain(|_, pool| {
        pool.retain(|job, state| {
            !(finished.contains(job) && matches!(state, ReservationState::Created { .. }))
        });
        !pool.is_empty()
    });
}

/// The reserved Job keys per pool, whatever their state. Test-only.
#[cfg(test)]
pub(super) fn outstanding_keys(inner: &Mutex<Reservations>) -> BTreeMap<String, BTreeSet<String>> {
    lock_absorbing(inner)
        .iter()
        .map(|(pool, jobs)| (pool.clone(), jobs.keys().cloned().collect()))
        .collect()
}
