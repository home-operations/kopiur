//! `Restore` failures: source repository derivation, selection paths, and
//! multi-repository source selection.

use thiserror::Error;

/// A `Restore` failure. Wrapped by
/// [`ValidationError::Restore`](super::ValidationError::Restore).
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum RestoreError {
    /// A `Restore` with `source.identity` did not set `spec.repository`. Identity
    /// sources cannot derive a repository, so it is required (ADR §3.6/§4.6).
    #[error(
        "restore source.identity requires spec.repository to be set (no Snapshot/SnapshotPolicy to derive it from)"
    )]
    RestoreSourceRepositoryRequired,

    /// A `Restore` `spec.selection.paths` entry is not a usable snapshot-relative
    /// path (absolute, `..`/`.`/empty segment, duplicate, nested inside another
    /// selected path, …). Rejected at admission because the mover joins each path
    /// onto the target mount: a path that could escape it, or that names the same
    /// tree twice, must never reach a restore.
    #[error(
        "invalid restore selection path spec.selection.paths[{index}] = {path:?}: {reason}. \
         Paths are relative to the snapshot root and '/'-separated, e.g. \"docs/report.odt\" \
         or \"music/album\""
    )]
    RestoreSelectionPathInvalid {
        /// Zero-based index of the offending entry in `spec.selection.paths`.
        index: usize,
        /// The offending value, verbatim.
        path: String,
        /// What is wrong and how to fix it.
        reason: String,
    },

    /// A `fromPolicy` restore names an explicit `spec.repository` that is not a
    /// member of the referenced `SnapshotPolicy`'s repository set — most likely
    /// a typo, and honoring it would silently read a repository the recipe
    /// never wrote to.
    #[error(
        "restore spec.repository {given} is not a repository of SnapshotPolicy `{policy}`. Fix: \
         set it to one of: {valid}, or use a snapshotRef/identity source to restore from \
         elsewhere"
    )]
    RestoreRepositoryNotInPolicy {
        /// Normalized key of the repository the restore named.
        given: String,
        /// The referenced `SnapshotPolicy`'s name.
        policy: String,
        /// Comma-joined normalized keys of the policy's repository set.
        valid: String,
    },

    /// A `fromPolicy` restore references a MULTI-repository `SnapshotPolicy`
    /// without selecting which repository to read — the operator must never
    /// guess (the N repositories are independent captures that can diverge).
    #[error(
        "SnapshotPolicy `{policy}` lists multiple repositories. Fix: set restore \
         spec.repository to one of: {valid}"
    )]
    RestoreRepositorySelectionRequired {
        /// The referenced `SnapshotPolicy`'s name.
        policy: String,
        /// Comma-joined normalized keys of the policy's repository set.
        valid: String,
    },
}
