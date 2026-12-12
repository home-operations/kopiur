//! `Maintenance` read models: the two run tracks and any pending manual run.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{ReadinessModeView, RunVerdictView};

/// One row of the maintenance table — a `Maintenance` resource's two run
/// tracks plus any pending manual run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MaintenanceRow {
    /// `metadata.namespace`.
    pub namespace: String,
    /// `metadata.name`.
    pub name: String,
    /// Repository this maintenance governs.
    pub repository: String,
    /// The owning repository, when this `Maintenance` was projected from a
    /// repository's `spec.maintenance`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// True when the operator owns this `Maintenance`; false when a user
    /// authored it, in which case the operator honors it but never rewrites it.
    pub managed_by_repository: bool,
    /// The quick-maintenance track.
    pub quick: RunStatusView,
    /// The full-maintenance track.
    pub full: RunStatusView,
    /// A manual run the user requested, if one is pending or recent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_run: Option<ManualRunView>,
    /// The effective `spec.readiness.mode`: whether `Ready` also waits on the
    /// maintenance runs succeeding.
    pub readiness_mode: ReadinessModeView,
    /// The `LastRunSucceeded` condition: `false` when the latest quick or full
    /// run failed, `true` when both latest runs succeeded, absent before any
    /// run completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_succeeded: Option<bool>,
    /// The `LastRunSucceeded` message while `lastRunSucceeded` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_failure: Option<String>,
    /// RFC3339 instant the `LastRunSucceeded` condition turned `False`: when
    /// the latest run started failing. Absent unless it is `False`. Dates a
    /// failed run even under `readiness.mode: Reconciled`, where `Ready` (and
    /// so `failingSince`) never moves on a failed run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_failed_at: Option<String>,
    /// RFC3339 instant its `Stalled=True` or `Ready=False` condition last
    /// changed: when it went wrong, not when it last succeeded. Absent while
    /// neither holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_since: Option<String>,
}

/// One maintenance track's run history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RunStatusView {
    /// RFC3339 timestamp of the last run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// RFC3339 timestamp of the next computed run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_scheduled_at: Option<String>,
    /// Failures since the last success.
    pub consecutive_failures: i64,
    /// Bytes the last run reclaimed by dropping unreachable content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_content_reclaimed_bytes: Option<i64>,
    /// How the most recent completed run of this track turned out. Absent
    /// until one completes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<RunVerdictView>,
}

/// A user-requested maintenance run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ManualRunView {
    /// RFC3339 timestamp of when the run was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<String>,
    /// `quick` or `full`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The run's current phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// RFC3339 timestamp of when the run finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}
