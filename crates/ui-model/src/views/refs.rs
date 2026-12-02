//! Shared references and status fragments: namespaced object references and the
//! condition/failure projections every kind's detail screen reuses.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One `status.conditions[]` entry, flattened for display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConditionView {
    /// `conditions[].type`, e.g. `Ready`.
    pub r#type: String,
    /// `conditions[].status` — `True`, `False`, or `Unknown`.
    pub status: String,
    /// `conditions[].reason`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `conditions[].message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// `conditions[].lastTransitionTime` as RFC3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transition_time: Option<String>,
}

/// Which of the two replication kinds a [`ReplicationRef`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ReplicationKind {
    /// `RepositoryReplication` — blobs synced to a bare backend.
    RepositoryReplication,
    /// `SnapshotReplication` — snapshots copied into another repository.
    SnapshotReplication,
}

/// A replication named with its kind and namespace, so a client never joins
/// on a bare name — two replications may share one across namespaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ReplicationRef {
    /// Which replication kind this is.
    pub kind: ReplicationKind,
    /// `metadata.namespace` of the replication.
    pub namespace: String,
    /// `metadata.name` of the replication.
    pub name: String,
}

/// A namespaced reference to a `SnapshotPolicy`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PolicyRef {
    /// `metadata.namespace` of the policy.
    pub namespace: String,
    /// `metadata.name` of the policy.
    pub name: String,
}

/// A namespaced reference to a `Snapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SnapshotRefView {
    /// `metadata.namespace` of the snapshot.
    pub namespace: String,
    /// `metadata.name` of the snapshot.
    pub name: String,
}

/// Why a run failed, in the terms the operator's own error classification uses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FailureView {
    /// The classified kopia error, e.g. `RepositoryUnreachable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kopia_error_class: Option<String>,
    /// The failure message shown to the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Exit code of the mover process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Whether the operator considers a retry likely to succeed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_recommended: Option<bool>,
    /// The mover operation that failed, e.g. `snapshot`, `restore`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
}
