//! The admission ledgers: in-process reservations that make
//! observe → decide → create atomic for mover Jobs ([`AdmissionLedger`]) and
//! snapshot-delete batches ([`DeleteAdmissionLedger`]), and verification Jobs
//! with their oldest-due queue ([`VerifyAdmissionLedger`]).

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod reservation;
mod serialize;
mod verify;

pub use reservation::{AdmissionGuard, CREATED_RESERVATION_TTL};
use reservation::{Reservations, insert_reservation, lock_swept, reserved_counts};
pub use serialize::{PoolLockGuard, PoolLocks, PoolScope};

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
/// ledger can over-admit but never under-admit.
///
/// **The reservation's life.** A granted reservation is handed back as an
/// [`AdmissionGuard`], held across the whole launch path, and ends one of
/// three ways:
///
/// - *The launch did not create a Job* (apply failed, mid-path error, early
///   return, unwinding panic): the guard's `Drop` releases it at once.
/// - *The Job was created* ([`AdmissionGuard::created`]): the reservation is
///   KEPT, and every pass through [`admit`](Self::admit) sweeps it once the
///   LIST can SEE the Job — from then on the observation counts the Job and the
///   promise is spent. It is deliberately not released on the create: a
///   concurrent reconcile whose LIST was issued before the create and answered
///   after it would find neither the Job nor a reservation, and over-admit. A
///   quorum LIST does not prevent that ordering; only keeping the reservation
///   until a LIST has shown the Job does.
/// - *The Job was created and vanished before any LIST showed it*: the
///   reservation expires after [`CREATED_RESERVATION_TTL`].
///
/// So a reservation cannot leak, and the one way the ledger can hold a slot
/// nothing occupies is the last case, bounded by that TTL.
///
/// **LIST and decision are one critical section per pool.** Keeping a created
/// Job's reservation until a LIST shows it is not sufficient alone: the LIST
/// that retires the reservation can be a NEWER one than a LIST still in
/// flight that predates the Job, and that older one would then find neither.
/// Every gate therefore holds [`serialize`](Self::serialize)'s async lock from
/// before its LIST until this ledger has decided, and releases it before the
/// Job is created. [`PoolLocks`] has the argument for why that closes it, and
/// why an admission retires only the reservations inside its lock's scope.
///
/// Cheap to clone (one `Arc`), and never touched at all on the uncapped default
/// path — [`admit_or_park`] checks [`PoolCaps::is_uncapped`] before the lock.
#[derive(Debug, Clone, Default)]
pub struct AdmissionLedger {
    inner: Arc<Mutex<Reservations>>,
    locks: PoolLocks,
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
        /// The held reservation — call [`AdmissionGuard::created`] once the Job
        /// is applied; dropping it without that releases the slot (the attempt
        /// failed).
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
        let scope = PoolScope::of(pool_key, caps.global.is_some());
        let mut held = lock_swept(&self.inner, &observed.seen, scope, Instant::now());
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
                    // this cannot happen: the sweep drops the reservation the
                    // moment the LIST can see the Job.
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
    /// Sweeps spent reservations first, exactly as [`admit`](Self::admit) does
    /// (and in the same [`PoolScope`], which is why it takes `caps`), so an
    /// unconditional admission cannot let a stale promise accumulate.
    pub fn reserve(
        &self,
        pool_key: &str,
        job_key: &str,
        observed: &ObservedPool,
        caps: PoolCaps,
    ) -> AdmissionGuard {
        let scope = PoolScope::of(pool_key, caps.global.is_some());
        let mut held = lock_swept(&self.inner, &observed.seen, scope, Instant::now());
        insert_reservation(&mut held, &self.inner, pool_key, job_key)
    }

    /// Wait for the lock that serializes this pool's observe → decide
    /// ([`PoolLocks`]). The gate holds the guard across its Job LIST and the
    /// [`admit`](Self::admit) / [`reserve`](Self::reserve) that judges it, with
    /// the SAME `pool_key` and `caps`, and drops it before creating the Job.
    pub async fn serialize(&self, pool_key: &str, caps: PoolCaps) -> PoolLockGuard {
        self.locks
            .lock(PoolScope::of(pool_key, caps.global.is_some()))
            .await
    }

    /// The pool-lock registry. Test-only.
    #[cfg(test)]
    pub(crate) fn locks_for_test(&self) -> &PoolLocks {
        &self.locks
    }

    /// Outstanding reservations, `pool key → job keys`, whatever their state.
    /// Test-only: production code must read the ledger through
    /// [`admit`](Self::admit) or [`reserve`](Self::reserve), the only places
    /// the decide-and-reserve pair is atomic.
    #[cfg(test)]
    pub(super) fn outstanding(&self) -> std::collections::BTreeMap<String, BTreeSet<String>> {
        self.outstanding_for_test()
    }

    /// [`outstanding`](Self::outstanding) for the reconcilers' own gate tests,
    /// which live in other modules. Same test-only contract.
    #[cfg(test)]
    pub(crate) fn outstanding_for_test(
        &self,
    ) -> std::collections::BTreeMap<String, BTreeSet<String>> {
        reservation::outstanding_keys(&self.inner)
    }

    /// Run the sweep's expiry as of `now`, as the next admission at that
    /// instant would. Test-only: lets a test reach
    /// [`CREATED_RESERVATION_TTL`] without sleeping.
    #[cfg(test)]
    pub(super) fn expire_for_test(&self, now: Instant) {
        drop(lock_swept(
            &self.inner,
            &BTreeSet::new(),
            PoolScope::AllPools,
            now,
        ));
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
    /// Create the batch Job now. Hold the guard until the create returns, and
    /// call [`AdmissionGuard::created`] once it succeeded.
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
/// guard releases on every exit that created no Job, a created Job's
/// reservation is kept until a LIST shows the Job or
/// [`CREATED_RESERVATION_TTL`] passes, LIST and decision are one critical
/// section per repository ([`serialize`](Self::serialize), see [`PoolLocks`]),
/// and a failover starts empty but can only over-admit, never under-admit).
/// A wave's reservation is also released as soon as its Job is known to have
/// FINISHED ([`finished`](Self::finished)).
///
/// One difference: a reservation never counts against the Job it was taken
/// for. Two reconciles of the SAME wave derive the same deterministic Job
/// name, and the second must fall through to the create's `409` dedup rather
/// than park behind its own sibling.
#[derive(Debug, Clone, Default)]
pub struct DeleteAdmissionLedger {
    inner: Arc<Mutex<Reservations>>,
    locks: PoolLocks,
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
        let scope = PoolScope::of(repo_key, caps.global.is_some());
        let mut held = lock_swept(&self.inner, &observed.seen, scope, Instant::now());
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

    /// Wait for the lock that serializes this repository's observe → decide
    /// ([`PoolLocks`]). The gate holds the guard across its batch-Job LIST and
    /// the [`admit`](Self::admit) that judges it, with the SAME `repo_key` and
    /// `caps`, and drops it before creating the Job.
    pub async fn serialize(&self, repo_key: &str, caps: DeleteCaps) -> PoolLockGuard {
        self.locks
            .lock(PoolScope::of(repo_key, caps.global.is_some()))
            .await
    }

    /// Release the reservations of batch Jobs known to have FINISHED
    /// (`finished`: their [`job_key`]s), without admitting anything.
    ///
    /// The deletion dispatcher LISTs a repository's batch Jobs on every member
    /// reconcile and REAPS the finished ones from that same list, while
    /// [`admit`](Self::admit) runs only when a new wave is ready to fire. Left
    /// to `admit` alone, a wave's created reservation would usually still be
    /// held when its Job was reaped, and the repository's next wave would wait
    /// out [`CREATED_RESERVATION_TTL`].
    ///
    /// Unlike the sweep, this needs no [`PoolLocks`] lock, because it retires
    /// a reservation for a different reason: not "a LIST counts this Job now"
    /// but "this Job occupies no slot any more". An older LIST still in flight
    /// that lacks the Job is then simply right about it. For the same reason
    /// only a `Created` reservation is released — one still `Launching`
    /// belongs to a wave that has not created its Job, whatever a finished
    /// Job of the same name says.
    pub fn finished(&self, finished: &BTreeSet<String>) {
        reservation::release_created(&mut reservation::lock_absorbing(&self.inner), finished);
    }

    /// Run the sweep's expiry as of `now`. Test-only, as
    /// [`AdmissionLedger::expire_for_test`].
    #[cfg(test)]
    pub(super) fn expire_for_test(&self, now: Instant) {
        drop(lock_swept(
            &self.inner,
            &BTreeSet::new(),
            PoolScope::AllPools,
            now,
        ));
    }
}
