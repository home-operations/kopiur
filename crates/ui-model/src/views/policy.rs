//! `SnapshotPolicy` and `SnapshotSchedule` read models.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{ConditionView, SnapshotRow};
use crate::graph::GateHit;

/// One row of the policies table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PolicyRow {
    /// `metadata.namespace`.
    pub namespace: String,
    /// `metadata.name`.
    pub name: String,
    /// Repositories this policy writes into.
    pub repositories: Vec<String>,
    /// True when the policy fans out to more than one repository.
    pub multi_repo: bool,
    /// `spec.suspend`.
    pub suspended: bool,
    /// RFC3339 timestamp of the most recent successful snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_successful_snapshot: Option<String>,
    /// RFC3339 timestamp of the most recent successful verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
    /// How many non-deleted `Snapshot` resources this policy currently owns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_snapshot_count: Option<i64>,
}

/// Everything the policy detail screen shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PolicyDetail {
    /// The same fields the table row shows.
    pub row: PolicyRow,
    /// The resolved kopia identity (`user@host:/path`) snapshots are written
    /// under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// The source paths the policy backs up.
    pub sources: Vec<String>,
    /// `spec.retention` — the GFS rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionView>,
    /// Per-repository verification state.
    pub verification: Vec<RepoVerificationView>,
    /// Schedules that fire this policy.
    ///
    /// Exact, not approximate: a `policySelector` is evaluated with the same
    /// matcher the operator's own schedule reconciler uses, `matchExpressions`
    /// included.
    pub schedules: Vec<ScheduleRow>,
    /// The most recent snapshots this policy produced.
    pub recent_snapshots: Vec<SnapshotRow>,
    /// Gates currently holding this policy back.
    pub gates: Vec<GateHit>,
    /// `status.conditions`.
    pub conditions: Vec<ConditionView>,
}

/// `SnapshotPolicy.spec.retention` — the GFS rules, `None` meaning unset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RetentionView {
    /// Most recent snapshots to keep regardless of age.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_latest: Option<i32>,
    /// Hourly slots to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_hourly: Option<i32>,
    /// Daily slots to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_daily: Option<i32>,
    /// Weekly slots to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_weekly: Option<i32>,
    /// Monthly slots to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_monthly: Option<i32>,
    /// Annual slots to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_annual: Option<i32>,
}

/// Verification state for one repository a policy writes into.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepoVerificationView {
    /// Name of the repository.
    pub repository: String,
    /// RFC3339 timestamp of the last successful verification there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
}

/// One row of the schedules table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScheduleRow {
    /// `metadata.namespace`.
    pub namespace: String,
    /// `metadata.name`.
    pub name: String,
    /// The single policy this schedule fires, when it names one directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    /// The label selector this schedule fires by, when it selects policies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_selector: Option<String>,
    /// `spec.schedule.cron`, including any `H` jitter token as written.
    pub cron: String,
    /// `spec.schedule.timezone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// `spec.suspend`.
    pub suspended: bool,
    /// RFC3339 timestamp of the last fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fire: Option<String>,
    /// RFC3339 timestamp of the next computed fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire: Option<String>,
    /// Name of the `Snapshot` the last fire produced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_snapshot: Option<String>,
    /// Failures since the last success; bounded by `failedJobsHistoryLimit`.
    pub consecutive_failures: i64,
    /// RFC3339 instant its `Stalled=True` or `Ready=False` condition last
    /// changed: when it went wrong, not when it last succeeded. Absent while
    /// neither holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_since: Option<String>,
}
