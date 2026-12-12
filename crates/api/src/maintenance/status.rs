//! `Maintenance.status` — lease holder, per-kind run results, and manual-run
//! bookkeeping.

use super::{ManualRunMode, ManualRunPhase};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Observed maintenance state: lease holder and per-kind run results.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceStatus {
    /// The `metadata.generation` this status reflects, for staleness detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// Current lease holder, if the lease has been claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership: Option<OwnershipStatus>,
    /// Last/next-run state for the quick maintenance schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick: Option<RunStatus>,
    /// Last/next-run state for the full maintenance schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<RunStatus>,
    /// Standard Kubernetes conditions surfacing maintenance health.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    /// State of the most recent annotation-requested out-of-band run; absent until one is requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_run: Option<ManualRunStatus>,
    /// Content-index blob count re-counted right after the most recent successful run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_index_blobs: Option<ObservedIndexBlobs>,
}

/// The repository's content-index blob count as re-counted immediately after a
/// successful maintenance run, with the instant it was taken.
///
/// Why this lives on `Maintenance` and not only on the repository: the
/// repository's own `status.storageStats.indexBlobCount` is written by the
/// bootstrap path, which runs on the catalog cadence and can be hours or days
/// stale. Compaction happens during maintenance, so the count right after a run
/// is the freshest truth there is — and without it the `IndexBlobHealth`
/// warning keeps quoting a pre-compaction number long after compaction fixed
/// it. The repository reconciler reads this and adopts it when it is newer than
/// its own observation, which is what the timestamp is for.
///
/// Written by the **mover**, best-effort (a `kopia index list` on an unhealthy
/// repository is exactly the slow case), and read by the repository
/// reconcilers. Absent when the recount did not complete — never `0`, which
/// would read as a perfectly healthy index.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObservedIndexBlobs {
    /// Number of content-index blobs (`kopia index list`) after the run.
    #[serde(default)]
    pub count: i64,
    /// RFC3339 instant the recount was taken. What makes this observation
    /// comparable against the repository's own `storageStats.indexBlobCountAt`,
    /// so whichever is newer wins rather than whichever was written last.
    #[serde(default)]
    pub observed_at: String,
}

/// Bookkeeping for the most recent annotation-requested run.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualRunStatus {
    /// The `run-requested` annotation value this status reflects (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<String>,
    /// The run kind that was performed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ManualRunMode>,
    /// Where the run is in its lifecycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<ManualRunPhase>,
    /// RFC3339 instant the run reached a terminal phase.
    // Deliberately serialized EVEN WHEN `None` (no `skip_serializing_if`), for
    // the same reason as `common::ReplicationManualRunStatus::completed_at`: a
    // non-terminal phase emits `"completedAt": null` so the merge-patch CLEARS
    // the previous run's stamp instead of leaving it standing over a fresh
    // `Running` (#394). The apiserver answers that null by deleting the key
    // (plain RFC-7386) or by storing the null verbatim — a nullable CRD field on
    // k8s 1.33 was observed doing the latter — and both decode back to `None`,
    // so no stale timestamp survives either way. Maintenance patches `manualRun`
    // unconditionally (no noop guard), so here the stake is a truthful status
    // rather than a non-converging write loop.
    //
    // This depends on `patch_status` sending `kube::api::Patch::Merge`
    // (`crates/controller/src/io/apply.rs`). Under `Patch::Apply` an explicit
    // null does NOT clear the field, and this contract silently breaks.
    //
    // Kept a plain comment rather than rustdoc on purpose: doc comments become
    // the CRD `description` (`kubectl explain`, docs/src/content/docs/field-reference.md).
    #[serde(default)]
    pub completed_at: Option<String>,
}

/// Observed ownership-lease state: who holds it and since when.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OwnershipStatus {
    /// The current lease holder's identity (matches `Ownership.owner`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// RFC3339 instant the lease was claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<String>,
}

/// Per-kind (quick/full) run status.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunStatus {
    /// RFC3339 instant of the most recent run of this kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// RFC3339 instant of the next scheduled run of this kind (cron + jitter, pinned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_scheduled_at: Option<String>,
    /// RFC3339 instant the controller last observed this kind's per-slot Job reach terminal success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_handled_at: Option<String>,
    /// Count of back-to-back failed runs of this kind; resets on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consecutive_failures: Option<i64>,
    /// Bytes of backend storage the most recent run of this kind actually freed:
    /// the blobs kopia deleted (unreferenced packs, superseded epoch indexes and
    /// expired logs), summed from the run history `kopia maintenance info`
    /// reports. It deliberately EXCLUDES kopia's snapshot-GC figure, which only
    /// marks contents deleted in the index and frees no storage until a later run
    /// removes the blobs. Absent when the run reclaimed nothing measurable — a
    /// quick run on an epoch-enabled repository only advances and compacts
    /// epochs, so there is no figure to report; `0` always means a measured zero,
    /// never "unknown".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_content_reclaimed_bytes: Option<i64>,
    /// How the most recent completed run of this kind turned out. Absent until
    /// a run of this kind completes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<crate::common::RunVerdict>,
}
