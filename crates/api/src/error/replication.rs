//! `RepositoryReplication` / `SnapshotReplication` failures: self-targets, mount
//! topology, identity selection, and pruning.

use super::describe::describe_overlapping_identities;
use thiserror::Error;

/// A `RepositoryReplication`/`SnapshotReplication` failure. Wrapped by
/// [`ValidationError::Replication`](super::ValidationError::Replication).
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum ReplicationError {
    /// A `RepositoryReplication`'s `destination` backend is identical to its
    /// source repository's backend (ADR-0005 §13(d)) — replicating a repository to
    /// itself is a no-op (or worse, a loop). The webhook rejects it.
    #[error(
        "RepositoryReplication destination is the same {backend} target as the source \
         repository. Fix: pick a different destination backend"
    )]
    ReplicationDestinationSameAsSource {
        /// The backend kind that both source and destination resolved to.
        backend: String,
    },

    /// Two distinct filesystem repositories in one replication share the same
    /// in-pod `backend.path`, so the mover Job would carry two volumeMounts at
    /// one `mountPath` — an invalid pod spec that otherwise fails only at
    /// Job-create time. Different volumes make them pass the self-target check;
    /// the mount topology is the problem.
    #[error(
        "the source and destination filesystem repositories both mount at {path:?} in the \
         replication mover pod. Fix: give one a different backend.path (e.g. /repo-dst); this \
         only changes the mount point, not where the data lives"
    )]
    ReplicationMountPathCollision {
        /// The shared in-pod mount path.
        path: String,
    },

    /// A `SnapshotReplication`'s `sourceRef` and `destinationRef` are the same
    /// reference (same kind, name, and effective namespace) — copying a
    /// repository's snapshots into itself is a no-op at best and duplicates
    /// every manifest at worst. The pure validator catches the literal same-ref
    /// case; the webhook additionally rejects two *different* refs that resolve
    /// to the same storage target (`backend_target_key`).
    #[error(
        "SnapshotReplication sourceRef and destinationRef both point at {kind} {name:?}. Fix: \
         point destinationRef at a different repository (typically the off-site one)"
    )]
    SnapshotReplicationSelfTarget {
        /// The shared repository kind (`Repository` or `ClusterRepository`).
        kind: String,
        /// The shared repository name both refs point at.
        name: String,
    },

    /// A `SnapshotReplication`'s `sourceRef` and `destinationRef` are two
    /// *different* references that resolve to the **same storage target**
    /// (`backend_target_key` — e.g. a namespaced `Repository` and a
    /// `ClusterRepository` both pointing at one bucket+prefix). The pure
    /// validator's [`Self::SnapshotReplicationSelfTarget`] catches the literal
    /// same-ref case; this is the webhook's resolved-backend backstop.
    #[error(
        "SnapshotReplication sourceRef ({source_ref}) and destinationRef ({destination_ref}) \
         use the same {backend} storage. Fix: point destinationRef at a repository on different \
         storage (typically the off-site one)"
    )]
    SnapshotReplicationSameStorage {
        /// The source reference, rendered as `Kind name` (with namespace when set).
        source_ref: String,
        /// The destination reference, rendered the same way.
        destination_ref: String,
        /// The backend kind both refs resolved to (e.g. `s3`).
        backend: String,
    },

    /// A `SnapshotReplication` combines `pruning: mirrorSource` with a
    /// `spec.selection` that overlaps kopia identities the DESTINATION's own
    /// `SnapshotPolicy`s write directly. Replicated copies would interleave
    /// with directly-written snapshots in those identities' histories, and
    /// mirror-source pruning deletes any copy whose `(identity, startTime)`
    /// vanished from the source — so a source-side deletion cascades into
    /// identities the destination does NOT merely mirror. Rejected as a
    /// data-loss combination.
    #[error(
        "spec.selection overlaps {} that the destination writes directly — with pruning: \
         mirrorSource, a deletion at the source would also delete the destination's own \
         snapshots. Fix: exclude them via spec.selection.identities.exclude, or drop pruning: \
         mirrorSource",
        describe_overlapping_identities(identities)
    )]
    SnapshotReplicationOverlapMirrorSource {
        /// Every overlapping `username@hostname[:path]` identity (the message
        /// truncates the rendered list to 5; this field carries all of them).
        identities: Vec<String>,
    },

    /// A `SnapshotReplication` identity matcher set none of
    /// `username`/`hostname`/`sourcePath`. An empty matcher constrains nothing —
    /// in an `include` list it would silently select EVERY identity, and in an
    /// `exclude` list it would silently exclude everything — so the intent must
    /// be spelled out instead.
    #[error(
        "identity matcher {field} sets none of username/hostname/sourcePath, so it matches \
         every identity. Fix: set at least one (globs allowed, e.g. username: \"pg-*\"), or \
         remove the matcher"
    )]
    EmptyIdentityMatcher {
        /// The offending matcher's field path (e.g.
        /// `"SnapshotReplication spec.selection.identities.include[0]"`).
        field: String,
    },

    /// A `SnapshotReplication` `pruning.retention` block set no `keep*` bucket.
    /// A retention that keeps nothing would prune every replicated copy on the
    /// next run — almost certainly a typo'd field name, so it is rejected
    /// rather than honored.
    #[error(
        "spec.pruning.retention sets no keep* count, so every replicated snapshot would be \
         pruned on the next run. Fix: set at least one of \
         keepLatest/keepHourly/keepDaily/keepWeekly/keepMonthly/keepAnnual, or omit pruning to \
         keep copies forever"
    )]
    RetentionKeepsNothing,
}
