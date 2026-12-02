//! `Snapshot` failures: discovered/adopted lifecycle rules and the per-Snapshot
//! repository pin.

use thiserror::Error;

/// A `Snapshot` lifecycle or repository-pin failure. Wrapped by
/// [`ValidationError::Snapshot`](super::ValidationError::Snapshot).
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum SnapshotError {
    /// A `Snapshot` with `origin: discovered` tried to set a `deletionPolicy` other
    /// than `Retain`. Discovered snapshots are forced `Retain` so the operator
    /// never deletes data it did not create (ADR §4.5).
    #[error(
        "origin: discovered snapshots must use deletionPolicy: Retain (got {got:?}); \
         the operator never deletes snapshots it did not create"
    )]
    DiscoveredMustRetain {
        /// The rejected `deletionPolicy` that was set (anything but `Retain`).
        got: String,
    },

    /// A `Snapshot` with `origin: discovered` or `origin: adopted` set
    /// `spec.onScheduleDelete`. Neither has an owning `SnapshotSchedule` for the
    /// field to apply to: a `discovered` snapshot's owner is a repository, and an
    /// `adopted` snapshot's owner is the `SnapshotPolicy` it was re-attached to —
    /// a stamped cascade policy on either is meaningless, so it is forbidden,
    /// exactly like a non-`Retain` `deletionPolicy` ([`Self::DiscoveredMustRetain`]).
    #[error(
        "origin: {origin} snapshots must not set onScheduleDelete (got {got:?}) — they have no \
         owning SnapshotSchedule. Fix: remove spec.onScheduleDelete"
    )]
    DiscoveredCannotSetOnScheduleDelete {
        /// The origin that forbids the field (`"discovered"` or `"adopted"`).
        origin: &'static str,
        /// The rejected `onScheduleDelete` value that was set.
        got: String,
    },

    /// A `Snapshot`'s repository pin (`spec.repository`) names a repository
    /// that is not in its `SnapshotPolicy`'s repository set — either the pin is
    /// wrong (a hand-written CREATE with a typo, refused at admission) or the
    /// recipe was edited out from under an existing Snapshot's mint-time pin
    /// (terminal for that CR). Proceeding against any OTHER repository would
    /// silently act on the wrong backend, and guessing is the one thing a
    /// backup operator must never do.
    #[error(
        "Snapshot spec.repository is {pin}, but SnapshotPolicy `{policy}` does not list it \
         (current: {valid}). Fix: use a listed repository or add it back to the policy; if the \
         policy changed after this Snapshot was created, delete the Snapshot"
    )]
    SnapshotPinNotInPolicy {
        /// Normalized key of the pinned repository (`Kind[/namespace]/name`).
        pin: String,
        /// The referenced `SnapshotPolicy`'s name.
        policy: String,
        /// Comma-joined normalized keys of the policy's current repository set.
        valid: String,
    },

    /// A `Snapshot` referencing a MULTI-repository `SnapshotPolicy` carries no
    /// `spec.repository` pin, so there is no way to know which of the N
    /// repositories this run targets. Raised both at admission (refusing to
    /// CREATE such a child) and as the controller-side backstop for stored
    /// rows; picking repository #1 silently is never an option.
    #[error(
        "Snapshot has no spec.repository, but SnapshotPolicy `{policy}` lists multiple \
         repositories. Fix: create it with `kubectl kopiur snapshot now` or a SnapshotSchedule, \
         which set it for you (delete and recreate an existing one)"
    )]
    MultiRepoSnapshotUnpinned {
        /// The referenced `SnapshotPolicy`'s name.
        policy: String,
    },

    /// A `Snapshot` with no `policyRef` (e.g. a `SnapshotReplication` copy CR
    /// or a discovered row) has no derivable repository: neither a
    /// `status.resolved.repository` pin, nor a `spec.repository` pin, nor a
    /// `Repository`/`ClusterRepository` owner reference.
    #[error(
        "cannot tell which repository Snapshot `{snapshot}` belongs to: it has no policyRef, no \
         spec.repository or status.resolved.repository, and no Repository/ClusterRepository \
         owner reference"
    )]
    SnapshotRepositoryUnresolvable {
        /// The `Snapshot`'s name.
        snapshot: String,
    },
}
