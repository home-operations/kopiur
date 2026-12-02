//! Phase *views*: each CR's `status.phase` plus an `Unknown { raw }` fallback,
//! and the snapshot origin marker.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// View of `Repository`/`ClusterRepository` `status.phase`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RepositoryPhaseView {
    /// Not reconciled yet.
    Pending,
    /// Connecting to or creating the kopia repository.
    Initializing,
    /// Connected and usable.
    Ready,
    /// Usable, but a health probe or maintenance run is failing.
    Degraded,
    /// Unusable.
    Failed,
    /// A phase this build does not recognize.
    Unknown {
        /// The phase string exactly as the operator wrote it.
        raw: String,
    },
}

/// View of `Snapshot` `status.phase`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SnapshotPhaseView {
    /// Admitted, no mover Job yet.
    Pending,
    /// A mover Job is running.
    Running,
    /// The kopia snapshot exists.
    Succeeded,
    /// The run failed.
    Failed,
    /// The kopia snapshot is being deleted.
    Deleting,
    /// Adopted from a kopia manifest found in the repository rather than
    /// produced by this operator.
    Discovered,
    /// The source had no changes, so no new kopia snapshot was written.
    Unchanged,
    /// A phase this build does not recognize.
    Unknown {
        /// The phase string exactly as the operator wrote it.
        raw: String,
    },
}

/// View of `Restore` `status.phase`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RestorePhaseView {
    /// Admitted, not started.
    Pending,
    /// Resolving the source snapshot and target claim.
    Resolving,
    /// A mover Job is writing files.
    Restoring,
    /// Files are on the target volume.
    Completed,
    /// The restore failed.
    Failed,
    /// A phase this build does not recognize.
    Unknown {
        /// The phase string exactly as the operator wrote it.
        raw: String,
    },
}

/// View of `RepositoryReplication`/`SnapshotReplication` `status.phase`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ReplicationPhaseView {
    /// Admitted, waiting for its next scheduled run.
    Pending,
    /// A replication run is in flight.
    Replicating,
    /// The last run completed.
    Succeeded,
    /// The last run failed.
    Failed,
    /// Suspended by the user.
    Suspended,
    /// A phase this build does not recognize.
    Unknown {
        /// The phase string exactly as the operator wrote it.
        raw: String,
    },
}

/// View of `Snapshot` `status.origin` — how the snapshot came to exist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum OriginView {
    /// Fired by a `SnapshotSchedule`.
    Scheduled,
    /// Created directly by a user.
    Manual,
    /// Found in the repository by a catalog scan.
    Discovered,
    /// A discovered snapshot that was taken over by a policy.
    Adopted,
    /// Copied in by a `SnapshotReplication`.
    Replicated,
}
