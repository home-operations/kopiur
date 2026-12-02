//! What a mutating action returns.

use super::SnapshotRefView;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// What a mutating action created, returned so the SPA can navigate straight to
/// the new object instead of polling a list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ActionReceipt {
    /// Which action ran, e.g. `snapshotNow`.
    pub kind: String,
    /// The resources the action created.
    pub created: Vec<SnapshotRefView>,
    /// RFC3339 timestamp of when the action was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<String>,
    /// Anything the user should know about the outcome — e.g. that a fan-out
    /// created fewer snapshots than repositories because some were suspended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}
