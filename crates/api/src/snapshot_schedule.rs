//! The `SnapshotSchedule` CRD — *when* a backup runs. Creates `Snapshot` CRs on a
//! cron schedule in the `SnapshotPolicy`'s namespace. ADR-0001 §3.5, ADR-0003 §4.4.
//!
//! ```
//! use kopiur_api::{SnapshotScheduleSpec, ConcurrencyPolicy};
//!
//! // The cluster path: YAML -> JSON value -> typed (never YAML -> typed).
//! let spec: SnapshotScheduleSpec = serde_json::from_value(serde_json::json!({
//!     "policyRef": { "name": "postgres-data" },
//!     "schedule": { "cron": "H 2 * * *", "jitter": "30m" },
//! }))
//! .unwrap();
//! assert_eq!(spec.policy_ref.as_ref().unwrap().name, "postgres-data");
//! // GitOps-friendly defaults: no immediate fire, not suspended, Forbid overlap.
//! assert!(!spec.schedule.run_on_create);
//! assert!(!spec.schedule.suspend);
//! assert_eq!(spec.schedule.concurrency_policy, ConcurrencyPolicy::Forbid);
//! ```

use crate::common::PolicyRef;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, LabelSelector};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Cron schedule that fires `Snapshot` CRs from a `SnapshotPolicy`.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "SnapshotSchedule",
    namespaced,
    status = "SnapshotScheduleStatus",
    shortname = "kopiasched",
    category = "kopiur",
    printcolumn = r#"{"name":"Config","type":"string","jsonPath":".spec.policyRef.name"}"#,
    printcolumn = r#"{"name":"Schedule","type":"string","jsonPath":".spec.schedule.cron"}"#,
    printcolumn = r#"{"name":"Suspended","type":"boolean","jsonPath":".spec.schedule.suspend"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
// §10/§15: exactly one of policyRef / policySelector (apiserver + CI validation,
// complementing the webhook validator). Both optional at the type level.
#[schemars(extend("x-kubernetes-validations" = [{
    "rule": "[has(self.policyRef), has(self.policySelector)].filter(x, x).size() == 1",
    "message": "exactly one of policyRef or policySelector"
}]))]
#[serde(rename_all = "camelCase")]
pub struct SnapshotScheduleSpec {
    /// The single `SnapshotPolicy` this schedule invokes; mutually exclusive with `policySelector`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_ref: Option<PolicyRef>,
    /// Label selector fanning out over `SnapshotPolicy` objects; mutually exclusive with `policyRef`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_selector: Option<LabelSelector>,
    /// Cron, jitter, timezone, and concurrency for the firing cadence.
    pub schedule: ScheduleSpec,
    /// Maximum number of failed `Snapshot` CRs from this schedule to retain
    /// (default `10`; `0` keeps none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_failed_jobs_history_limit")]
    pub failed_jobs_history_limit: Option<u32>,
    /// Deletion semantics for the Snapshots this schedule produced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion: Option<ScheduleDeletionSpec>,
    /// Whether this schedule's `Ready` condition also reflects how its runs
    /// turn out. Absent means `mode: Reconciled` (runs are reported on the
    /// `LastRunSucceeded` condition but never make the schedule un-Ready). Set
    /// `mode: RunOutcome` when a GitOps health check should gate on the
    /// scheduled backups actually succeeding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<crate::common::ReadinessSpec>,
}

/// Deletion semantics for a schedule's produced `Snapshot`s (sub-object per
/// docs/src/content/docs/dev/api-conventions.md §4 so future deletion knobs slot in without
/// API breakage).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleDeletionSpec {
    /// Stamped onto every produced Snapshot at creation (`spec.onScheduleDelete`)
    /// and consulted by the Snapshot finalizer when the owning schedule is gone
    /// or replaced. Absent resolves to `Retain`.
    #[serde(default = "default_on_schedule_delete")]
    #[schemars(default = "default_on_schedule_delete")]
    pub on_schedule_delete: crate::common::ScheduleDeletePolicy,
}

fn default_on_schedule_delete() -> crate::common::ScheduleDeletePolicy {
    crate::common::ScheduleDeletePolicy::Retain
}

/// The effective cascade policy for a schedule: `spec.deletion.onScheduleDelete`
/// when the sub-object is present, else `Retain`. (A default nested under an
/// ABSENT optional sub-object does not materialize server-side — every read
/// goes through this resolver.)
pub fn effective_on_schedule_delete(
    deletion: Option<&ScheduleDeletionSpec>,
) -> crate::common::ScheduleDeletePolicy {
    deletion.map(|d| d.on_schedule_delete).unwrap_or_default()
}

/// schemars default for [`SnapshotScheduleSpec::failed_jobs_history_limit`] —
/// [`DEFAULT_FAILED_JOBS_HISTORY_LIMIT`](crate::consts::DEFAULT_FAILED_JOBS_HISTORY_LIMIT)
/// (`10`), matching `effective_failed_jobs_history_limit`'s absent→CONST
/// resolution. Returns the field's `Option` type so schemars 1 emits the
/// schema `default:`.
fn default_failed_jobs_history_limit() -> Option<u32> {
    Some(crate::consts::DEFAULT_FAILED_JOBS_HISTORY_LIMIT)
}

/// serde/schemars `default` for [`ScheduleSpec::run_on_create`] — `false`
/// (ADR-0005 §1). A named fn so it backs BOTH `#[serde(default = ...)]` and
/// `#[schemars(default = ...)]`, which is what makes schemars 1 emit the OpenAPI
/// `default:` in the generated CRD schema.
fn default_run_on_create() -> bool {
    false
}

/// serde/schemars `default` for [`ScheduleSpec::concurrency_policy`] — `Forbid`
/// (ADR-0005 §1). Same dual-attribute pattern as [`default_run_on_create`].
fn default_concurrency_policy() -> ConcurrencyPolicy {
    ConcurrencyPolicy::Forbid
}

/// Cron schedule with deterministic jitter, timezone, and concurrency controls.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSpec {
    /// Cron expression with Jenkins-style `H` substitution.
    pub cron: String,
    /// Deterministic jitter (Go-style duration), derived from `(scheduleUID, slot)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter: Option<String>,
    /// IANA timezone the cron is evaluated in; absent uses the controller's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Whether to fire immediately on create (default `false`).
    #[serde(default = "default_run_on_create")]
    #[schemars(default = "default_run_on_create")]
    pub run_on_create: bool,
    /// Skip future firings while true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspend: bool,
    /// How to handle a firing while a prior run is still in flight (default `Forbid`).
    #[serde(default = "default_concurrency_policy")]
    #[schemars(default = "default_concurrency_policy")]
    pub concurrency_policy: ConcurrencyPolicy,
    /// If a slot is missed by more than this many seconds, skip it instead of firing late.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_deadline_seconds: Option<i64>,
}

/// What to do when a previous run is still in flight. Closed enum, default `Forbid`. ADR §4.1 (G5/G18).
///
/// ```
/// use kopiur_api::ConcurrencyPolicy;
///
/// // The safe default: never let runs pile up.
/// assert_eq!(ConcurrencyPolicy::default(), ConcurrencyPolicy::Forbid);
/// // Serializes as the bare PascalCase string the CRD schema expects.
/// assert_eq!(
///     serde_json::to_value(ConcurrencyPolicy::Replace).unwrap(),
///     serde_json::json!("Replace"),
/// );
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum ConcurrencyPolicy {
    /// Hold the new run while a run of the same policy is in flight, whether this
    /// schedule started it or not (a manual run, another schedule), rather than
    /// let runs pile up (default).
    #[default]
    Forbid,
    /// Allow the new run to start alongside the in-flight one.
    Allow,
    /// Cancel this schedule's in-flight run and start the new one in its place.
    /// A run this schedule did not start is never cancelled; the slot waits for it.
    Replace,
}

/// Observed state of a `SnapshotSchedule`: pinned firing slots and failure run.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotScheduleStatus {
    /// The `metadata.generation` this status reflects, for staleness detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// Most recent firing (cron + jitter, pinned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_schedule: Option<ScheduleRef>,
    /// The next firing slot the controller has computed (cron + jitter, pinned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_schedule: Option<ScheduleRef>,
    /// The most recent firing whose `Snapshot` succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_successful_schedule: Option<ScheduleRef>,
    /// Count of back-to-back failed runs; resets on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consecutive_failures: Option<i64>,
    /// The newest firing whose `Snapshot`s have all finished, and how it turned
    /// out. A firing still in flight never replaces it. Absent until a firing
    /// completes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_completed_run: Option<ScheduleRunOutcome>,
    /// Standard Kubernetes conditions surfacing schedule health.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}

/// The most `Snapshot` names [`ScheduleRunOutcome::failed_snapshots`] records
/// (its schema `maxItems`). The controller truncates to this same constant, so
/// the schema bound and the writer cannot drift apart.
pub const MAX_RECORDED_FAILED_SNAPSHOTS: usize = 10;

/// The outcome of one completed firing (`status.lastCompletedRun`): every
/// `Snapshot` the slot created has finished.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRunOutcome {
    /// The RFC3339 slot instant this firing was scheduled for (the same value
    /// `lastSchedule.at` records).
    pub at: String,
    /// RFC3339 instant the last of the firing's `Snapshot`s finished.
    pub completed_at: String,
    /// `Succeeded` when every `Snapshot` of the firing succeeded (a no-change
    /// run counts as success), otherwise `Failed`.
    pub verdict: crate::common::RunVerdict,
    /// How many of the firing's `Snapshot`s succeeded.
    pub succeeded: u32,
    /// How many of the firing's `Snapshot`s failed.
    pub failed: u32,
    /// Names of the failed `Snapshot`s, at most 10 (see `failed` for the
    /// total).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = MAX_RECORDED_FAILED_SNAPSHOTS))]
    pub failed_snapshots: Vec<String>,
}

/// A pinned schedule slot and (optionally) the `Snapshot` it created.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRef {
    /// The RFC3339 instant this slot fired (or is scheduled to); also accepts the `scheduledAt` alias.
    #[serde(
        default,
        alias = "scheduledAt",
        skip_serializing_if = "Option::is_none"
    )]
    pub at: Option<String>,
    /// The `Snapshot` CR this slot produced, when one was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<SnapshotReference>,
    /// The IANA timezone the cron was evaluated in when this slot was pinned. This
    /// struct is shared by `nextSchedule`, `lastSchedule` and
    /// `lastSuccessfulSchedule`, so the field appears on all three, but the
    /// controller only ever WRITES it on `nextSchedule` — it is a property of a pin
    /// the controller may still have to invalidate, not a record of a slot that
    /// already fired. Recorded so the controller can detect an
    /// effective-timezone change — a `spec.schedule.timezone` edit or a change to
    /// the target repository's `scheduleDefaults.timezone` — and invalidate the
    /// pinned wall-clock slot, recomputing it in the new zone. Absent on legacy
    /// pins written before this field existed (treated as "unchanged").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// The deterministic jitter window (Go-style duration, e.g. `10m`) the cron was
    /// spread by when this slot was pinned. This struct is shared by `nextSchedule`,
    /// `lastSchedule` and `lastSuccessfulSchedule`, so the field appears on all
    /// three, but the controller only ever WRITES it on `nextSchedule` — it is a
    /// property of a pin the controller may still have to invalidate, not a record
    /// of a slot that already fired. Recorded for the
    /// same reason as the pinned `timezone`: the window may be INHERITED from the
    /// target repository's `scheduleDefaults.jitter`, so a change to that default (or
    /// to `spec.schedule.jitter`) must invalidate the pinned wall-clock slot and
    /// recompute it in the new window — otherwise the edit would only take effect an
    /// arbitrary slot later. Absent both when no jitter applies and on legacy pins
    /// written before this field existed; an absent recorded window is treated as
    /// "unchanged" so an upgrade never churns an established pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter: Option<String>,
    /// The `spec.schedule.cron` expression this slot was computed from, as written
    /// when it was pinned. Like `timezone` and `jitter`, only ever WRITTEN on
    /// `nextSchedule`. Recorded so a cron edit invalidates the pinned slot at once
    /// instead of letting the OLD expression fire one more time. Compared with
    /// whitespace normalized, so re-spacing the expression is not a change. Absent
    /// on pins written before this field existed, which is treated as "unchanged"
    /// (the slot is recomputed with the new expression at its next natural re-pin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
}

/// A by-name reference to a `Snapshot` CR created by a schedule slot.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotReference {
    /// The `Snapshot`'s `metadata.name` (same namespace as the schedule).
    pub name: String,
}

#[cfg(test)]
mod tests;
