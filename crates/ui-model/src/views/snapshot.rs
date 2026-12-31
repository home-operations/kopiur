//! `Snapshot` read models: the table row, the detail screen, its upload
//! counters and lineage.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{
    ConditionView, FailureView, OriginView, RetentionPreview, SnapshotPhaseView, SnapshotRefView,
};
use crate::graph::GateHit;

/// One row of the snapshots table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotRow {
    /// `metadata.namespace`.
    pub namespace: String,
    /// `metadata.name`.
    pub name: String,
    /// `status.phase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<SnapshotPhaseView>,
    /// `status.origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<OriginView>,
    /// Name of the `SnapshotPolicy` this snapshot was taken under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    /// Name of the repository the snapshot lives in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// `status.kopiaSnapshotId` — the kopia manifest ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kopia_snapshot_id: Option<String>,
    /// The kopia identity (`user@host:/path`) of the policy that took the snapshot,
    /// or the recorded one when it is not known to be a policy's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// The identity kopia recorded, only when it is not [`Self::identity`]: behind a
    /// kopia server with `snapshotIdentity: Login`. It is what kopia's own tools and a
    /// restore by identity take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_identity: Option<String>,
    /// `status.startTime` as RFC3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// `status.endTime` as RFC3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
    /// Logical size of the snapshotted tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
    /// Bytes this snapshot actually added to the repository after dedup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_new: Option<i64>,
    /// Files considered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_total: Option<i64>,
    /// Files kopia could not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_failed: Option<i64>,
    /// Whether the kopia manifest carries a retention pin, exempting it from
    /// GFS pruning.
    pub pinned: bool,
    /// `spec.deletionPolicy` — `Delete`, `Retain`, or `Orphan`.
    ///
    /// **Absent means the CR sets none, and must not be rendered as a default.**
    /// The schema carries no `default:` — deliberately, because the effective
    /// policy is context-dependent: a produced backup behaves as `Delete`, a
    /// *discovered* one is forced to `Retain`, and which of those applies is the
    /// operator's decision at delete time, not a value this field mirrors. A UI
    /// that filled the blank with "Delete" would tell the owner of a discovered
    /// snapshot that confirming would destroy data the operator will in fact
    /// keep — and a UI that filled it with "Retain" would say the opposite to
    /// everyone else.
    ///
    /// Render an absent value as "not set (the operator decides)" and say what
    /// the deletion will do only when this field says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_policy: Option<String>,
    /// For replicated snapshots: the repository the copy came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
}

/// Everything the snapshot detail screen shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotDetail {
    /// The same fields the table row shows.
    pub row: SnapshotRow,
    /// Full kopia upload counters, when the run recorded them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<SnapshotStatsView>,
    /// Wall-clock duration between `startTime` and `endTime`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<i64>,
    /// The source paths the snapshot covered.
    pub sources: Vec<String>,
    /// Where this snapshot came from and where it has been copied to.
    pub lineage: Lineage,
    /// Whether the governing retention policy would keep this snapshot today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_preview: Option<RetentionPreview>,
    /// Failure detail, present when the run failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureView>,
    /// Last lines of the mover Job's log.
    pub log_tail: Vec<String>,
    /// `status.conditions`.
    pub conditions: Vec<ConditionView>,
    /// Gates currently holding this snapshot back.
    pub gates: Vec<GateHit>,
    /// Whether the UI may open a browse session against this snapshot.
    pub browsable: bool,
    /// Why browsing is unavailable, when `browsable` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browse_blocker: Option<String>,
}

/// `Snapshot.status.stats` — kopia's upload counters for one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotStatsView {
    /// Logical size of the snapshotted tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
    /// Bytes added to the repository after dedup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_new: Option<i64>,
    /// Files seen for the first time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_new: Option<i64>,
    /// Files whose contents changed since the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_modified: Option<i64>,
    /// Files reused unchanged from the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_unchanged: Option<i64>,
    /// Files kopia could not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_failed: Option<i64>,
}

/// Where a snapshot came from and where it has been copied to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Lineage {
    /// The repository this snapshot was replicated in from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from_repository: Option<String>,
    /// The kopia manifest ID in the source repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_manifest_id: Option<String>,
    /// `Snapshot` resources that are copies of this one.
    pub copies: Vec<SnapshotRefView>,
}
