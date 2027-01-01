//! `SnapshotPolicy` and `SnapshotSchedule` read models.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{ConditionView, ReadinessModeView, SnapshotRow, TriggerView};
use crate::graph::{GateHit, Health};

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
    /// Those of `repositories` that do not exist, so the policy cannot back up
    /// into them. A repository the caller may not see is never listed here.
    #[serde(default)]
    pub missing_repositories: Vec<String>,
    /// Those of `repositories` the caller may not list, so whether they exist is
    /// not known.
    #[serde(default)]
    pub not_visible_repositories: Vec<String>,
    /// Coarse health, as the overview counts it and the graph draws it: failed
    /// while a gate wedges it or none of its repositories exist, degraded while
    /// only some of them exist, unknown while the caller may not see one of
    /// them. It does not judge the runs; `lastRunSucceeded`
    /// does.
    pub health: Health,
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
    /// The effective `spec.readiness.mode`: whether `Ready` also waits on the
    /// runs succeeding.
    pub readiness_mode: ReadinessModeView,
    /// The `LastRunSucceeded` condition: `true` when every cell's latest
    /// counted run succeeded, `false` when any cell's failed, absent before
    /// any run completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_succeeded: Option<bool>,
    /// The `LastRunSucceeded` message while `lastRunSucceeded` is `false`:
    /// which cells failed, in the operator's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_failure: Option<String>,
    /// RFC3339 instant the `LastRunSucceeded` condition turned `False`: when
    /// the latest run started failing. Absent unless it is `False`. Dates a
    /// failed run even under `readiness.mode: Reconciled`, where `Ready` (and
    /// so `failingSince`) never moves on a failed run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_failed_at: Option<String>,
    /// The GitOps manual trigger, when the spec asks for one or a run was
    /// recorded for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<TriggerView>,
}

/// Everything the policy detail screen shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PolicyDetail {
    /// The same fields the table row shows.
    pub row: PolicyRow,
    /// The resolved kopia identity (`user@host:/path`) the policy goes by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// The identity kopia records its snapshots under, only when it is not
    /// [`Self::identity`]: behind a kopia server with `snapshotIdentity: Login`. Absent
    /// when there is no single one, with several volumes or repositories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_identity: Option<String>,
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
    /// Back-to-back failed firings since the last successful one
    /// (`status.consecutiveFailures`).
    pub consecutive_failures: i64,
    /// The effective `spec.readiness.mode`: whether `Ready` also waits on the
    /// firings succeeding.
    pub readiness_mode: ReadinessModeView,
    /// The `LastRunSucceeded` condition: `true` when the newest completed
    /// firing succeeded, `false` when it failed, absent before any firing
    /// completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_succeeded: Option<bool>,
    /// The `LastRunSucceeded` message while `lastRunSucceeded` is `false`:
    /// which `Snapshot`s of the firing failed, in the operator's words.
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
    /// Gates that stop this schedule firing.
    #[serde(default)]
    pub gates: Vec<GateHit>,
}
