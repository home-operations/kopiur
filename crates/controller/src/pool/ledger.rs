//! The admission ledgers: in-process reservations that make
//! observe → decide → create atomic for mover Jobs ([`AdmissionLedger`]) and
//! snapshot-delete batches ([`DeleteAdmissionLedger`]), and verification Jobs
//! with their oldest-due queue ([`VerifyAdmissionLedger`]).

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

mod verify;

pub use verify::{
    VERIFY_WAITER_TTL, VerifyAdmissionLedger, VerifyRequest, VerifySlotGuard, VerifyVerdict,
};

use super::observe::ObservedPool;
use super::verdict::{PoolCaps, PoolClass, PoolVerdict, pool_verdict};

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;
#[cfg(doc)]
use crate::naming::repo_label;

// --- the admission ledger: making observe→decide→create atomic ---------------

/// Reservations, `pool key → the {namespace}/{name} of each Job promised but not
/// yet observed`. A [`BTreeMap`]/[`BTreeSet`] rather than a hash map because the
/// contents are tiny (one entry per in-flight admission) and a stable ordering
/// makes a `Debug` dump of a failing test readable.
type Reservations = BTreeMap<String, BTreeSet<String>>;

/// Take a ledger lock, recovering from a poisoned mutex.
///
/// A poisoned lock here means some reconcile panicked while holding it. Every
/// guarded value (the reservation sets, the verify waiter queue) is plain
/// strings and timestamps with no broken invariant to inherit, and refusing to
/// admit anything ever again would be a far worse failure than carrying on, so
/// the poison is deliberately absorbed.
fn lock_absorbing<T>(inner: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The in-process record of admissions this leader has GRANTED but whose Jobs a
/// LIST cannot see yet.
///
/// **Why this exists.** [`observe_live_pool`] and the Job `apply` that follows
/// it are separated by the whole launch path — mover-identity resolution,
/// credential projection, source staging — many API round-trips wide. Two
/// `Snapshot`s created a millisecond apart are reconciled concurrently
/// (`KOPIUR_RECONCILE_CONCURRENCY`, default 8); both LIST an empty pool, both
/// see `0 < 1`, both `Admit`, and a `maxConcurrentJobs: 1` repository runs two
/// movers. The LIST is a read of the past; the ledger is the record of the
/// decisions that have already been made against it. Decide and reserve happen
/// under ONE lock ([`AdmissionLedger::admit`]) — that atomicity is the fix.
///
/// **Why in-process state is sound.** Only the LEADER reconciles (leader
/// election), so there is never a second replica whose ledger this would have to
/// agree with. On failover the new leader starts EMPTY, which reopens exactly
/// the pre-fix window for the length of one reconcile pass — a bounded,
/// once-per-failover overshoot rather than a steady-state one. The observed LIST
/// remains the source of truth; the ledger only ever ADDS to it, so a lost
/// ledger can over-admit but never under-admit (it cannot park a repository that
/// has room).
///
/// **Why it cannot leak.** A granted reservation is handed back as an
/// [`AdmissionGuard`] whose `Drop` releases it, so every exit from the launch
/// path — Job applied, apply failed, mid-path error, early return — releases it
/// exactly once, including on an unwinding panic. On top of that, every pass
/// through [`admit`](Self::admit) sweeps any reservation whose Job the LIST can
/// now SEE: observed truth supersedes a promise, so even a reservation somehow
/// held past its Job's creation cannot park a repository forever.
///
/// Cheap to clone (one `Arc`), and never touched at all on the uncapped default
/// path — [`admit_or_park`] checks [`PoolCaps::is_uncapped`] before the lock.
#[derive(Debug, Clone, Default)]
pub struct AdmissionLedger {
    inner: Arc<Mutex<Reservations>>,
}

/// The [`AdmissionLedger`]'s answer for one run: [`pool_verdict`]'s decision
/// taken against `observed + reservations`, with the reservation attached.
#[derive(Debug)]
pub enum LedgerVerdict {
    /// Mint the mover Job now. `reservation` is `Some` whenever the ledger was
    /// consulted at all — EVERY admitted class occupies its slot from the
    /// instant it is promised, and the guard MUST be held until the Job exists.
    /// `None` only when the gate short-circuited before the ledger: the
    /// uncapped default ([`PoolCaps::is_uncapped`]), where there is no budget
    /// to protect, and the callers' own "the gate did not run" cases.
    Admit {
        /// The held reservation — drop it once the Job is applied (or the
        /// attempt failed).
        reservation: Option<AdmissionGuard>,
    },
    /// Hold the run. Carries the EFFECTIVE counts (observed plus outstanding
    /// reservations) that produced the decision, so the park message names the
    /// numbers the gate actually judged against.
    Park {
        /// Effective live pooled Jobs against THIS repository.
        repo_live: usize,
        /// Effective live pooled Jobs across every repository.
        global_live: usize,
    },
}

/// A held pool reservation. Releases it on `Drop`.
///
/// RAII rather than an explicit release call because the launch path has many
/// exits (a `?` on any of a dozen awaits, an early `return` on a missing
/// dependency, a panic) and each one must release. A forgotten release would
/// park the repository until the operator restarted.
#[derive(Debug)]
#[must_use = "the reservation is released when this guard drops; bind it for the \
              whole window between the admission and the Job's creation"]
pub struct AdmissionGuard {
    inner: Arc<Mutex<Reservations>>,
    pool_key: String,
    job_key: String,
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let mut held = lock_absorbing(&self.inner);
        if let Some(pool) = held.get_mut(&self.pool_key) {
            pool.remove(&self.job_key);
            // Prune the empty set so an install with many repositories does not
            // accumulate one map entry per pool key it has ever admitted from.
            if pool.is_empty() {
                held.remove(&self.pool_key);
            }
        }
    }
}

impl AdmissionLedger {
    /// Decide and reserve **atomically**: sweep spent reservations, add the
    /// outstanding ones to `observed`, run [`pool_verdict`] over the sum, and —
    /// on `Admit` — record this run's reservation, all under one lock.
    ///
    /// `pool_key` is the [`repo_label`] value; `job_key` is [`job_key`] over the
    /// namespace and name of the Job this run is about to create. The Job key is
    /// the reservation's identity precisely because it is what the sweep can
    /// match against [`ObservedPool::seen`] — and it makes a repeated reserve for
    /// one run idempotent, since re-inserting the same key into the set is a
    /// no-op.
    ///
    /// Exhaustive over [`PoolClass`]: a new pooled work kind cannot compile
    /// until its reservation behavior is decided here.
    pub fn admit(
        &self,
        pool_key: &str,
        job_key: &str,
        observed: &ObservedPool,
        class: PoolClass,
        caps: PoolCaps,
    ) -> LedgerVerdict {
        let mut held = lock_swept(&self.inner, &observed.seen);
        let (repo_reserved, global_reserved) = reserved_counts(&held, pool_key, None);
        let repo_live = observed.repo_live + repo_reserved;
        let global_live = observed.global_live + global_reserved;
        match pool_verdict(class, repo_live, global_live, caps) {
            PoolVerdict::Park {
                repo_live,
                global_live,
            } => LedgerVerdict::Park {
                repo_live,
                global_live,
            },
            PoolVerdict::Admit => {
                let reservation = match class {
                    // EVERY admitted class reserves, including the never-parked
                    // one. A restore has no decision of its OWN to protect —
                    // it is admitted at and over every cap — but its slot is
                    // taken from this instant, and a concurrently reconciling
                    // backup that LISTed the pool before the restore's Job
                    // existed would otherwise see spare capacity and launch
                    // beside it. The double-charge that once justified skipping
                    // this cannot happen: `sweep_observed` drops the
                    // reservation the moment the LIST can see the Job.
                    PoolClass::Backup | PoolClass::Replication | PoolClass::Restore => {
                        insert_reservation(&mut held, &self.inner, pool_key, job_key)
                    }
                };
                LedgerVerdict::Admit {
                    reservation: Some(reservation),
                }
            }
        }
    }

    /// Reserve a slot with **no verdict at all** — the unconditional admission
    /// [`PoolClass::Restore`] gets.
    ///
    /// Deliberately a separate entry point rather than a `Restore` call into
    /// [`admit`](Self::admit): a restore has no park outcome, and giving its
    /// call site a [`LedgerVerdict`] would hand it a `Park` variant it must
    /// then dispose of at RUNTIME — an `unreachable!()`, or worse a silent
    /// `_ =>`. Returning the guard directly makes "a restore was parked"
    /// unrepresentable in the type the restore path actually holds, which is
    /// the property this repo trades Go for.
    ///
    /// Sweeps spent reservations first, exactly as [`admit`](Self::admit) does,
    /// so an unconditional admission cannot let a stale promise accumulate.
    pub fn reserve(
        &self,
        pool_key: &str,
        job_key: &str,
        observed: &ObservedPool,
    ) -> AdmissionGuard {
        let mut held = lock_swept(&self.inner, &observed.seen);
        insert_reservation(&mut held, &self.inner, pool_key, job_key)
    }

    /// Outstanding reservations, `pool key → job keys`. Test-only: production
    /// code must read the ledger through [`admit`](Self::admit) or
    /// [`reserve`](Self::reserve), the only places the decide-and-reserve pair
    /// is atomic.
    #[cfg(test)]
    pub(super) fn outstanding(&self) -> Reservations {
        self.outstanding_for_test()
    }

    /// [`outstanding`](Self::outstanding) for the reconcilers' own gate tests,
    /// which live in other modules. Same test-only contract.
    #[cfg(test)]
    pub(crate) fn outstanding_for_test(&self) -> Reservations {
        lock_absorbing(&self.inner).clone()
    }
}

/// The caps a snapshot-delete batch is admitted against (issue #477).
///
/// Unlike [`PoolCaps`], the per-repository cap is NEVER absent: delete batches
/// are single-flight per repository by default
/// ([`kopiur_api::consts::effective_max_concurrent_delete_jobs`]), because
/// parallel bulk deletes against one repository only multiply index loads and
/// write contention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteCaps {
    /// `spec.concurrency.maxConcurrentDeleteJobs`, default 1.
    pub repo: NonZeroUsize,
    /// The cluster-wide `KOPIUR_MAX_CONCURRENT_DELETE_JOBS` backstop (`None` =
    /// uncapped), counted across EVERY repository.
    pub global: Option<NonZeroUsize>,
}

/// [`DeleteAdmissionLedger::admit`]'s answer.
#[derive(Debug)]
pub enum DeleteVerdict {
    /// Create the batch Job now. Hold the guard until the create returns.
    Admit(AdmissionGuard),
    /// Hold this wave. Carries the effective counts (observed plus other waves'
    /// reservations) the decision was taken against.
    Park {
        /// Effective live delete batches against THIS repository.
        repo_live: usize,
        /// Effective live delete batches across every repository.
        global_live: usize,
    },
}

/// The [`AdmissionLedger`] pattern for snapshot-delete batch Jobs: observe →
/// decide → reserve under ONE lock, so concurrently reconciling members of one
/// repository cannot all LIST "no batch running" and each launch one (the ~33
/// concurrent Jobs of issue #477).
///
/// A separate ledger rather than a [`PoolClass`]: delete batches are not in the
/// mover pool (see [`counts_toward_repo_pool`]) and have their own caps, so
/// sharing reservations would let a deletion wave occupy a backup slot. It
/// reuses the pool's reservation primitives and inherits their contracts (the
/// guard releases on every exit, observed Jobs sweep their reservation, and a
/// failover starts empty but can only over-admit, never under-admit).
///
/// One difference: a reservation never counts against the Job it was taken
/// for. Two reconciles of the SAME wave derive the same deterministic Job
/// name, and the second must fall through to the create's `409` dedup rather
/// than park behind its own sibling.
#[derive(Debug, Clone, Default)]
pub struct DeleteAdmissionLedger {
    inner: Arc<Mutex<Reservations>>,
}

impl DeleteAdmissionLedger {
    /// Decide and reserve atomically. `repo_key` is the repository's
    /// [`repo_label`] value and `job_key` the [`job_key`] of the batch Job this
    /// wave would create. `observed` counts LIVE delete batch Jobs, and its
    /// `seen` names every batch Job the LIST returned.
    pub fn admit(
        &self,
        repo_key: &str,
        job_key: &str,
        observed: &ObservedPool,
        caps: DeleteCaps,
    ) -> DeleteVerdict {
        let mut held = lock_swept(&self.inner, &observed.seen);
        let (repo_reserved, global_reserved) = reserved_counts(&held, repo_key, Some(job_key));
        let repo_live = observed.repo_live + repo_reserved;
        let global_live = observed.global_live + global_reserved;
        let at_repo_cap = repo_live >= caps.repo.get();
        let at_global_cap = caps.global.is_some_and(|c| global_live >= c.get());
        if at_repo_cap || at_global_cap {
            return DeleteVerdict::Park {
                repo_live,
                global_live,
            };
        }
        DeleteVerdict::Admit(insert_reservation(
            &mut held,
            &self.inner,
            repo_key,
            job_key,
        ))
    }
}

/// Take the ledger lock and sweep every reservation the LIST can now see: the
/// first step of every admission, in every ledger, so none can decide against
/// a promise its Job has already superseded.
fn lock_swept<'a>(
    inner: &'a Mutex<Reservations>,
    seen: &BTreeSet<String>,
) -> std::sync::MutexGuard<'a, Reservations> {
    let mut held = lock_absorbing(inner);
    sweep_observed(&mut held, seen);
    held
}

/// Outstanding reservations `(in pool_key, across every pool)`, not counting
/// `except`'s.
///
/// `except` is the own-key exclusion the delete and verify ledgers apply: two
/// reconciles of the SAME run derive the same deterministic Job name, and the
/// second must fall through to the create's dedup rather than wait behind its
/// own sibling. The mover pool passes `None` and counts every reservation, its
/// long-standing behavior.
fn reserved_counts(held: &Reservations, pool_key: &str, except: Option<&str>) -> (usize, usize) {
    let count = |pool: &BTreeSet<String>| {
        pool.iter()
            .filter(|k| except.is_none_or(|own| k.as_str() != own))
            .count()
    };
    let in_pool = held.get(pool_key).map_or(0, count);
    (in_pool, held.values().map(count).sum())
}

/// Record one reservation and hand back the guard that releases it.
///
/// The single spelling of "take a slot", shared by [`AdmissionLedger::admit`]
/// and [`AdmissionLedger::reserve`]. Two spellings could drift on the key, and a
/// drifted key is a reservation the sweep can never match — held until its guard
/// drops, and invisible to the dedupe in between.
///
/// Takes the already-held guard, so the caller's decide-and-reserve stays under
/// ONE lock acquisition.
fn insert_reservation(
    held: &mut Reservations,
    inner: &Arc<Mutex<Reservations>>,
    pool_key: &str,
    job_key: &str,
) -> AdmissionGuard {
    held.entry(pool_key.to_string())
        .or_default()
        .insert(job_key.to_string());
    AdmissionGuard {
        inner: Arc::clone(inner),
        pool_key: pool_key.to_string(),
        job_key: job_key.to_string(),
    }
}

/// Drop every reservation whose Job the LIST can now SEE.
///
/// The defensive half of the leak story (the [`AdmissionGuard`] is the primary
/// one). A reservation is a promise that a Job is about to exist; once it DOES
/// exist, the observation counts it and the promise is spent. Sweeping on the
/// Job's existence — not its liveness — is deliberate: a Job already terminal
/// (or TTL-suspended) means the run it stood for is over, so its reservation is
/// stale either way.
fn sweep_observed(held: &mut Reservations, seen: &BTreeSet<String>) {
    if seen.is_empty() {
        return;
    }
    held.retain(|_, pool| {
        pool.retain(|job| !seen.contains(job));
        !pool.is_empty()
    });
}
