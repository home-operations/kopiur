//! `Restore.status` — observed state, per-claim records, retry bookkeeping, and
//! the admission-pinned resolution.

use super::{RestoreClaimPhase, RestorePhase};
use crate::common::{ObjectRef, RepositoryRef, ResolvedIdentity};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Observed state of a Restore, written by the controller/mover.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreStatus {
    /// Current lifecycle phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RestorePhase>,
    /// The pinned source kind (`SnapshotRef`/`FromPolicy`/`Identity`); backs the `SOURCE` printer column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// `metadata.generation` last reconciled, so stale status is detectable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// The source resolved and pinned at admission; never re-resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedRestore>,
    /// Resolved target details (the PVC written to / populator handshake).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<RestoreTargetStatus>,
    /// Start/end timestamps of a direct restore's last run. Absent for a
    /// `target.populator` restore, which runs once per claim, and for a restore
    /// that finished under an operator that did not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<RestoreTiming>,
    /// When the `policy.waitTimeout` window OPENED (RFC3339) — the first reconcile on which
    /// the restore could actually proceed (its repository reached `Ready`, and for a
    /// `target.populator` a PVC already claims it), NOT when the Restore was created. The
    /// window does NOT open while the referenced `Repository` object or `fromPolicy`
    /// `SnapshotPolicy` doesn't exist: the restore parks in `Pending`
    /// (`ReferentAvailable=False`, reason `RestoreReferentMissing`) and stays unstamped. It
    /// DOES still open for a `snapshotRef` whose `Snapshot` row doesn't exist yet (so
    /// `onMissingSnapshot` can fire for a ref that never appears) and for a restore whose
    /// mover Job already launched. Stamped once and then honored verbatim, so the window
    /// survives controller restarts and Job pod retries; cleared when a populator re-opens
    /// resolution for a re-created claim, so that claim gets the full window again. Absent
    /// means the window has not opened yet (or no `policy.waitTimeout` is configured, in
    /// which case there is no window to anchor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_started_at: Option<String>,
    /// When the `policy.waitTimeout` window was PAUSED (RFC3339) because the
    /// repository was suspended (`spec.suspend: true`) or not `Ready` (its
    /// backend unreachable) while this restore — or one of its populator
    /// claims — was still waiting to launch. Set on the first such pass that
    /// finds an open window; on the first pass after the repository is
    /// available again, every still-waiting anchor
    /// (`waitStartedAt`, and each unlaunched claim's `waitStartedAt`) is moved
    /// forward by the paused interval and this field is cleared, so time spent
    /// suspended or in an outage never consumes the window. Absent when nothing
    /// is paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_paused_at: Option<String>,
    /// Bytes/files restored so far, patched periodically by the mover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<RestoreProgress>,
    /// Standard Kubernetes conditions carrying the human-readable status/reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    /// The last lines of the run's output, written by the mover at the terminal transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// Structured terminal-failure detail (kopia error class, stderr tail, retry hint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::common::FailureBlock>,
    /// Retry bookkeeping for a direct restore whose mover could not reach the
    /// repository (`policy.onRepositoryUnavailable: Retry`). Absent for a
    /// populator restore, which tracks it per claim under `claims.<pvc>.retry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RestoreRetryStatus>,
    /// Cleanup bookkeeping: when the projected credential copy was last
    /// reclaimed. Cleared each time a new mover Job is launched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<crate::snapshot::CleanupStatus>,
    /// Per-claimant state for a `target.populator` restore, keyed by the claiming
    /// PVC's name (#443).
    ///
    /// A populator `Restore` is claimed by EVERY PVC whose `spec.dataSourceRef`
    /// names it, not just the first, and each claimant gets its own prime PVC, its
    /// own mover `Job` and its own kopia source path — so each needs its own state.
    /// A **map**, not a list, because an RFC-7386 merge patch merges map keys but
    /// REPLACES arrays: N concurrent populate movers each patch only their own key
    /// and can never clobber a sibling (the same reason as
    /// `SnapshotPolicyStatus.verificationStamps`).
    ///
    /// Absent for a direct `target.pvc`/`target.pvcRef` restore, which keeps using
    /// the top-level `resolved`/`target`/`waitStartedAt`/`logTail`/`failure`.
    ///
    /// The schema renders as an object with `additionalProperties`, which PRUNES
    /// unknown keys — so every field any writer (controller or mover) puts under
    /// `claims.<pvc>` must exist on `RestoreClaimStatus`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub claims: std::collections::BTreeMap<String, RestoreClaimStatus>,
    /// Where this populator restore's prime PVCs and mover Jobs live when that
    /// is not the `Restore`'s own namespace: set under the repository's
    /// `execution.mode: Central`, absent otherwise. Pinned before anything is
    /// created there, so cleanup finds the objects even after the repository's
    /// `execution` is edited or the repository is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<RestoreExecutionStatus>,
}

/// The pinned location of a centrally executed populator restore.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreExecutionStatus {
    /// The namespace holding the prime PVCs and mover Jobs (the operator
    /// namespace).
    pub namespace: String,
}

/// The state of ONE claiming PVC of a `target.populator` restore (#443).
///
/// Written by the controller (every field except `resolved`/`observedAt`/
/// `logTail`/`failure`) and by that claim's mover `Job`, which nests its status
/// patch under `status.claims.<pvc>` and deliberately omits `phase` — the
/// controller owns claim phase exactly as it owns the top-level one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreClaimStatus {
    /// `metadata.uid` of the claiming PVC this record describes. A record whose
    /// uid no longer matches the live claimant is STALE — the PVC was deleted and
    /// re-created — so the claim re-arms and the old claim's prime PVC / Job / PV
    /// are reaped under the recorded uid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// Lifecycle phase of this claim; absent means "not observed yet".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RestoreClaimPhase>,
    /// Machine-readable reason for the current phase (`PopulatingPrimePvc`,
    /// `MoverJobFailed`, `SourcePathAmbiguous`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Human-readable what / why / fix for the current phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The kopia source path this claim restores FROM, derived from the policy's
    /// `sourcePathStrategy` (or pinned from `source.fromPolicy.sourcePath`).
    /// Recorded so a fan-out restore is auditable: each claim shows which member's
    /// data it read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// The source this claim resolved and pinned; never re-resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedRestore>,
    /// The prime PVC provisioned for this claim's populate handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_prime: Option<String>,
    /// The mover `Job` populating this claim's prime PVC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// When THIS claim's `policy.waitTimeout` window opened (RFC3339) — the first
    /// pass on which this claim could actually proceed. Per-claim because
    /// claimants appear at different times: a sibling created an hour later gets
    /// its own full window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_started_at: Option<String>,
    /// When this claim's mover last patched (RFC3339). Mover-owned: every
    /// `StatusUpdate` carries it, and the field must exist here or the schema's
    /// `additionalProperties` pruning would silently drop the mover's whole patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    /// The last lines of this claim's mover output, written once at its terminal
    /// transition. Mover-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// Structured terminal-failure detail for this claim. Mover-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::common::FailureBlock>,
    /// Retry bookkeeping for this claim after a repository outage.
    /// Controller-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RestoreRetryStatus>,
}

/// Retry bookkeeping for a restore (or one populator claim) whose mover could
/// not reach the repository. Controller-owned.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRetryStatus {
    /// Failed attempts counted so far.
    #[serde(default)]
    pub attempts: u32,
    /// When the first counted attempt failed (RFC3339); `repositoryRetry.within`
    /// is measured from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_failed_at: Option<String>,
    /// The earliest time the next attempt may start (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<String>,
    /// `metadata.uid` of the mover Job whose failure `attempts` already
    /// includes, so the same failed Job is never counted twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted_job_uid: Option<String>,
    /// Why the last attempt failed. Kept here because the failed Job and the
    /// mover's own failure detail are removed before the next attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<RetryFailure>,
}

/// Why a retried restore attempt failed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetryFailure {
    /// The kopia error class (e.g. `RepositoryUnavailable`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub class: String,
    /// The mover operation that failed (e.g. `repository connect`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    /// A one-line description of the failure.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// Which outcome the source resolution pinned, once and never re-resolved.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
pub enum ResolutionOutcome {
    /// The source resolved to a concrete kopia snapshot (see `kopiaSnapshotID`).
    Snapshot,
    /// The source matched no snapshot; `Continue` chose an empty (deploy-or-restore) volume.
    NoSnapshot,
}

/// The source resolved and pinned at admission, so a restore never silently retargets.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRestore {
    /// Which outcome the resolution pinned (`Snapshot`/`NoSnapshot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<ResolutionOutcome>,
    /// The exact kopia snapshot manifest id the source resolved to; pinned once.
    #[serde(
        default,
        rename = "kopiaSnapshotID",
        skip_serializing_if = "Option::is_none"
    )]
    pub kopia_snapshot_id: Option<String>,
    /// The concrete `Snapshot` CR the source resolved to, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<ObjectRef>,
    /// The repository the snapshot lives in, resolved from the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// Timestamp at which the source was pinned (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<String>,
    /// The resolved kopia identity (`username@hostname:path`) of the snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ResolvedIdentity>,
}

/// Resolved restore target details written to status.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTargetStatus {
    /// Populator handshake (passive / pvc-create modes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_prime: Option<String>,
    /// The PVC actually written to (created or pre-existing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_ref: Option<ObjectRef>,
}

/// Start/end timestamps of a restore run.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTiming {
    /// When the mover began work on the restore, connecting to the repository
    /// included (RFC3339). Written by the mover pod when it ends, completed or
    /// failed. When the Job retried its pod, these are the times of the last pod
    /// that could report: one that was killed (out of memory, evicted) writes
    /// nothing, and the times of the pod before it stay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// When that same pod completed or failed the restore (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
}

/// Live progress counters patched by the mover during a restore.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreProgress {
    /// Total bytes restored so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_restored: Option<i64>,
    /// Total files restored so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_restored: Option<i64>,
}
