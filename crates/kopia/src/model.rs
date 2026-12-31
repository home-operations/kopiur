//! Typed models for kopia `--json` output (kopia 0.23).
//!
//! These structs are modeled against the *actual* JSON kopia emits, captured by
//! round-tripping a filesystem repository. Field names match kopia's keys
//! exactly via `#[serde(rename_all = "camelCase")]` (plus explicit `rename`s
//! where kopia diverges, e.g. `uniqueIDHex`). None of these use
//! `deny_unknown_fields`: kopia adds fields across releases and we must tolerate
//! them. Times are `chrono::DateTime<Utc>`.
//!
//! Note on stdout vs stderr: kopia prints its progress (`Snapshotting ...`,
//! `Restored N files`) to **stderr** and the machine-readable `--json` result
//! to **stdout**. The client parses stdout only.

mod entry;
mod maintenance;
mod policy;
mod repository;
mod snapshot;
pub use entry::{DirEntry, DirManifest, DirSummaryLite, EntryKind};
pub use maintenance::{
    CleanupLogsStats, CleanupSupersededIndexesStats, DeleteUnreferencedPacksStats, IndexBlobEntry,
    KIND_CLEANUP_LOGS_STATS, KIND_CLEANUP_SUPERSEDED_INDEXES_STATS, MaintenanceCadence,
    MaintenanceInfo, MaintenanceRun, MaintenanceRunExtra, MaintenanceSchedule, TASK_CLEANUP_LOGS,
    TASK_DELETE_SUPERSEDED_EPOCH_INDEXES, TASK_DELETE_UNREFERENCED_PACKS_STATS,
    TASK_FULL_DELETE_BLOBS, TASK_QUICK_DELETE_BLOBS, reclaimed_bytes_since,
};
pub use policy::{PolicyEntry, PolicyRetention};
pub use repository::{
    BlobRetention, ClientOptions, ContentFormat, EpochParameters, RepositoryStatus, StorageInfo,
};
pub use snapshot::{
    DirSummary, EntryError, RootEntry, SnapshotCreateOutcome, SnapshotCreateResult,
    SnapshotListEntry, SnapshotSource, SnapshotStats, partition_incomplete, user_tags,
};

#[cfg(test)]
mod tests;
