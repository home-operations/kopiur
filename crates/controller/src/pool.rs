//! Per-repository mover-Job **pool membership**: which flavors of mover Job
//! count toward a repository's `spec.concurrency.maxConcurrentJobs`, and the
//! label that makes the pool countable with one selector.
//!
//! Membership is a policy decision, so it lives in exactly ONE place: the
//! exhaustive `match` in [`counts_toward_repo_pool`]. Every mover-spawning path
//! names its [`MoverJobKind`] there, so "does a pin Job compete with backups?"
//! has a single answer that a test can read off, rather than N label blocks
//! that can silently disagree. A new mover flavor cannot be added to
//! [`MoverJobKind`] without deciding — the `match` has no `_ =>` arm.
//!
//! The label itself is [`kopiur_api::consts::REPO_POOL_LABEL`], stamped through
//! `inputs.labels` so `build_job` mirrors it onto both the `Job` and its pod
//! template.
//!
//! The second half of this module is the **admission gate** the label makes
//! possible: [`observe_live_pool`] counts the pool with ONE selector,
//! [`pool_verdict`] — pure, exhaustive, no IO — decides whether a run may mint
//! its mover Job now or must park, and [`AdmissionLedger`] makes the
//! observe→decide→create sequence atomic so two simultaneous reconciles cannot
//! both read an empty pool: observe→decide is one critical section per pool
//! ([`PoolLocks`]), and the reservation it leaves covers the create until a
//! later LIST shows the Job. The pieces are deliberately split so every
//! interesting case is a table-driven unit test rather than a cluster fixture.
//!
//! **Every admitted run reserves, restores included.** "Never parked" and "never
//! counted" are different claims, and conflating them cost the cap its
//! guarantee once: a restore that took no reservation was invisible between its
//! own admission and its Job's appearance in the LIST, so a backup reconciling
//! in that window saw spare capacity and launched beside it. A restore now holds
//! a reservation from the instant it is admitted ([`reserve_slot`]) — it is
//! still admitted at and over every cap, it simply DISPLACES the routine work it
//! was always documented to displace, from the decision rather than from the
//! Job.

mod ledger;
mod membership;
mod observe;
mod park;
mod verdict;
mod verify_gate;

pub use ledger::{
    AdmissionGuard, AdmissionLedger, CREATED_RESERVATION_TTL, DeleteAdmissionLedger, DeleteCaps,
    DeleteVerdict, LedgerVerdict, PoolLockGuard, PoolLocks, PoolScope, VERIFY_WAITER_TTL,
    VerifyAdmissionLedger, VerifyRequest, VerifySlotGuard, VerifyVerdict,
};
pub use membership::{MoverJobKind, counts_toward_repo_pool, repo_pool_label};
pub use observe::{
    ObservedPool, count_pool, job_key, job_occupies_slot, observe_labelled, observe_live_pool,
    observe_pool,
};
pub use park::{
    POOL_WAIT_REQUEUE, admit_or_park, pool_wait_requeue, repo_display, reserve_slot,
    slot_acquired_message, slot_gate_is_false, waiting_for_slot_message,
};
pub use verdict::{PoolCaps, PoolClass, PoolVerdict, pool_verdict};
pub use verify_gate::{VerifyAdmission, admit_verify};

#[cfg(test)]
mod tests;
