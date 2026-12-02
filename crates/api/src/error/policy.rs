//! `SnapshotPolicy` repository-shape failures: `spec.repository` vs
//! `spec.repositories`, duplicates, and multi-repository incompatibilities.

use thiserror::Error;

/// A `SnapshotPolicy` repository-shape failure. Wrapped by
/// [`ValidationError::Policy`](super::ValidationError::Policy).
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum PolicyError {
    /// A `SnapshotPolicy` set neither or both of `spec.repository` /
    /// `spec.repositories`. Exactly one of the two shapes must be present —
    /// neither leaves the recipe with no target at all, and both leaves it
    /// ambiguous whether the single ref is a ninth member or a leftover.
    /// Mirrors the spec-level CEL rule on `SnapshotPolicySpec`.
    #[error(
        "exactly one of spec.repository and spec.repositories must be set (got {got}). Fix: set \
         spec.repository for one repository, or spec.repositories to list 1-8"
    )]
    PolicyRepositoryExactlyOne {
        /// Which invalid shape was found: `"neither"` or `"both"`.
        got: &'static str,
    },

    /// `SnapshotPolicy.spec.repositories` lists the same repository twice
    /// (after normalizing kind + effective namespace + name). Each run would
    /// back the source into that repository twice under one kopia identity —
    /// two interleaved writers corrupting one snapshot history, exactly the
    /// hazard the identity-collision guard exists to prevent.
    #[error(
        "spec.repositories[{first}] and spec.repositories[{second}] both name {key}. Fix: \
         remove the duplicate entry"
    )]
    PolicyRepositoriesDuplicate {
        /// The normalized repository key both entries resolve to
        /// (`Kind[/namespace]/name`).
        key: String,
        /// Index of the first occurrence in `spec.repositories`.
        first: usize,
        /// Index of the duplicate occurrence in `spec.repositories`.
        second: usize,
    },

    /// A code path that genuinely requires a SINGLE repository (the
    /// [`single_repository_ref`](crate::snapshot_policy::single_repository_ref)
    /// accessor's `Multi` arm) was handed a multi-repository policy. This is
    /// NOT an admission refusal — `spec.repositories` is fully supported; a
    /// multi-repo policy's per-repository work is addressed through each
    /// child `Snapshot`'s `spec.repository` pin, never through a policy-level
    /// "the one repository" read, so any consumer still asking for one fails
    /// loudly here instead of silently picking repository #1.
    #[error(
        "this operation needs a single repository, but the SnapshotPolicy uses \
         spec.repositories. Fix: select the repository explicitly (the Snapshot's \
         spec.repository, or the operation's repository selector)"
    )]
    PolicySingleRepositoryRequired,

    /// A `SnapshotPolicy` combines `spec.hooks` with `spec.repositories`.
    /// Hooks quiesce the workload around ONE capture; with N concurrent
    /// fan-out children the first finisher runs the after-snapshot (thaw)
    /// hooks while the other N-1 movers are still reading — voiding the
    /// quiesce guarantee — and serializing the children would multiply the
    /// freeze window by N. Refused as an unsatisfiable consistency contract.
    #[error(
        "spec.hooks cannot be combined with spec.repositories — the first copy to finish would \
         run the after-snapshot hooks while the others are still reading. Fix: use \
         spec.repository with hooks, plus a SnapshotReplication to copy snapshots to the second \
         repository"
    )]
    PolicyHooksWithRepositories,
}
