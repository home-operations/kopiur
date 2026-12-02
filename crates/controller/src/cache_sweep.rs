//! Periodic cleanup of **central persistent cache claims** (#760): the
//! `mover.cache.mode: Persistent` PVCs of `execution.mode: Central` movers,
//! which live in the operator namespace.
//!
//! Such a claim cannot carry an owner reference (its owner is in another
//! namespace), so the garbage collector never reaches it. The owner's finalizer
//! deletes it with the owner, and [`crate::io::ensure_cache_pvc`] deletes a
//! claim whose owner can no longer do that. This pass is the backstop for what
//! neither sees, and for claims a live owner no longer uses. A tenant cannot
//! delete a PVC in the operator namespace, so nothing else would:
//!
//! - **The owner is gone**: its finalizer was removed by hand, or the operator
//!   was downgraded to a version whose finalizer does not know these claims.
//! - **A live `SnapshotPolicy` no longer uses the claim**: the policy stopped
//!   backing up to the claim's repository, the repository stopped using
//!   `execution.mode: Central`, the cache stopped being `mode: Persistent`, or
//!   the policy no longer selects the source PVC of a per-source claim.
//! - **The in-namespace predecessor**: once a policy keeps its cache centrally
//!   for a repository, the `kopiur-cache-<policy>` claim it used beside itself
//!   for that repository can never be mounted again.
//!
//! The decision ([`claim_verdict`]) is pure and conservative: anything the pass
//! cannot read with certainty is kept. A deleted cache costs one cold run and
//! no backup data, but a claim is only deleted on positive evidence, and never
//! from under a mover ([`retire_and_delete`]).

mod pass;
mod retire;
mod verdict;

pub use pass::*;
pub use retire::*;
pub use verdict::*;

#[cfg(test)]
mod tests;
