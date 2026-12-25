//! Fleet-level read models: the per-kind health tally, the namespace list,
//! and the dashboard's status report.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::graph::Health;

/// The nine kopiur kinds the console shows, as one closed vocabulary.
///
/// The SPA keys each kind's identity (colour, glyph, label) on this, so a new
/// kind cannot reach the console without being given one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ObjectKind {
    /// `Repository`.
    Repository,
    /// `ClusterRepository`.
    ClusterRepository,
    /// `Maintenance`.
    Maintenance,
    /// `SnapshotPolicy`.
    SnapshotPolicy,
    /// `SnapshotSchedule`.
    SnapshotSchedule,
    /// `Snapshot`.
    Snapshot,
    /// `Restore`.
    Restore,
    /// `RepositoryReplication`.
    RepositoryReplication,
    /// `SnapshotReplication`.
    SnapshotReplication,
}

/// How many objects of one kind are in one health state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HealthCount {
    /// The state.
    pub health: Health,
    /// How many objects are in it.
    pub count: u32,
}

/// One kind's objects in scope, split by health.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct KindTally {
    /// The kind.
    pub kind: ObjectKind,
    /// Every object of this kind in scope (for snapshots, only the window; for
    /// restores, the window plus every one that has not finished).
    pub total: u32,
    /// Non-zero states only, worst first: failed, degraded, pending, unknown,
    /// suspended, healthy. Together with `not_visible` they add up to `total`.
    pub by_health: Vec<HealthCount>,
    /// Objects whose state is not known only because it depends on something
    /// the caller may not see, such as a policy writing to a
    /// `ClusterRepository` they may not list. Not in `by_health`: an `unknown`
    /// there is about the object, and this is about the caller's rights.
    #[serde(default)]
    pub not_visible: u32,
    /// The caller may not list this kind in scope, so it was not counted:
    /// `total` is 0 because nothing was read, not because there is nothing.
    /// The other kinds are counted all the same.
    #[serde(default)]
    pub refused: bool,
}

/// `GET /api/v1/overview` — the fleet by kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OverviewView {
    /// All nine kinds, in [`ObjectKind`] order, zero-total ones included.
    pub kinds: Vec<KindTally>,
    /// Snapshots, and restores that have finished, are counted over this many
    /// trailing hours.
    pub snapshot_window_hours: u32,
    /// RFC3339 instant the tallies were taken.
    pub generated_at: String,
}

/// A namespace that holds kopiur objects the caller may see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NamespaceSummary {
    /// The namespace.
    pub name: String,
    /// How many namespaced kopiur objects in it the caller may see.
    pub objects: u32,
}

/// The dashboard's top-level status, wrapping the `kopiur-ops` status report
/// verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StatusOverview {
    /// The `kopiur_ops::status::StatusReport` as JSON, passed straight through.
    ///
    /// Deliberately opaque on the wire (`unknown` in TypeScript): the report is
    /// the CLI's own shape and evolves with it, so pinning a second copy of it
    /// here would guarantee drift. The SPA narrows it at the point of use.
    #[ts(type = "unknown")]
    pub report: serde_json::Value,
    /// RFC3339 timestamp of when the server assembled the report, so relative
    /// times ("2 minutes ago") are computed against the server's clock.
    pub now: String,
}
