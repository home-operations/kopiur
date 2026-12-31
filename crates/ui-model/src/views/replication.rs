//! `RepositoryReplication`/`SnapshotReplication` read models.

use super::ReplicationPhaseView;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One row of the repository-replications table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepositoryReplicationRow {
    /// `metadata.namespace`.
    pub namespace: String,
    /// `metadata.name`.
    pub name: String,
    /// Repository whose blobs are copied.
    pub source: String,
    /// Which backend variant the copy is written to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_backend: Option<String>,
    /// `spec.schedule.cron`.
    pub cron: String,
    /// `spec.suspend`.
    pub suspended: bool,
    /// `status.phase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<ReplicationPhaseView>,
    /// RFC3339 timestamp of the last successful replication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_replicated: Option<String>,
    /// RFC3339 timestamp of the next computed run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_scheduled_at: Option<String>,
    /// Bytes the last run copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_replicated_bytes: Option<i64>,
    /// Blobs the last run copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_replicated_blobs: Option<i64>,
    /// RFC3339 instant its `Stalled=True` or `Ready=False` condition last
    /// changed: when it went wrong, not when it last succeeded. Absent while
    /// neither holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_since: Option<String>,
}

/// One row of the snapshot-replications table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotReplicationRow {
    /// `metadata.namespace`.
    pub namespace: String,
    /// `metadata.name`.
    pub name: String,
    /// Repository snapshots are read from.
    pub source: String,
    /// Repository snapshots are copied into.
    pub destination: String,
    /// `spec.schedule.cron`.
    pub cron: String,
    /// `spec.suspend`.
    pub suspended: bool,
    /// `status.phase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<ReplicationPhaseView>,
    /// RFC3339 timestamp of the last successful replication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_replicated: Option<String>,
    /// Kopia identities the last run's selector matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identities_selected: Option<u32>,
    /// Snapshots the last run copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots_copied: Option<u32>,
    /// Snapshots the last run skipped because the destination already had them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_present: Option<u32>,
    /// Snapshots the last run failed to copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<u32>,
    /// Snapshots the last run pruned from the destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned: Option<u32>,
    /// Copies the last run found missing from the destination, deleted by
    /// something other than Kopiur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_copies_removed: Option<u32>,
    /// Copies that lack files kopia could not read from the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damaged_copies: Option<u32>,
    /// RFC3339 instant its `Stalled=True` or `Ready=False` condition last
    /// changed: when it went wrong, not when it last succeeded. Absent while
    /// neither holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_since: Option<String>,
}

/// Both replication tables, as `GET /api/v1/replications` answers them.
///
/// The two kinds copy different things — one syncs a repository's blobs to a
/// bare backend, the other migrates selected snapshots between repository CRs —
/// so they keep separate row types and are returned side by side rather than
/// forced into a shared shape that would fit neither.
///
/// Lives here rather than in the server crate even though it is an envelope: a
/// wire type declared next to its handler is a type `export_all` never emits,
/// and the SPA is forbidden from hand-writing a shape the server owns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ReplicationsView {
    /// Whole-repository blob syncs.
    pub repository: Vec<RepositoryReplicationRow>,
    /// Snapshot-level copies between repositories.
    pub snapshot: Vec<SnapshotReplicationRow>,
}
