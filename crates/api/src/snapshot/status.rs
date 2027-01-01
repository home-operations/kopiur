//! `Snapshot.status` — observed state, cleanup/staging/hook records, kopia
//! snapshot info, and the run-time resolution pins.

#[cfg(doc)]
use super::Snapshot;
use super::{Origin, SnapshotPhase};
use crate::common::{CredentialProjection, RepositoryRef, ResolvedIdentity};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Observed state of a [`Snapshot`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotStatus {
    /// Current lifecycle phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<SnapshotPhase>,
    /// Canonical origin (also mirrored to the `origin` label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// `metadata.generation` last reconciled, for staleness detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// The kopia artifact this CR represents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotInfo>,
    /// Start/end/duration of the snapshot run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<SnapshotTiming>,
    /// Byte/file counts parsed from kopia's JSON output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<SnapshotStats>,
    /// The mover Job backing this run; absent for discovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobStatus>,
    /// Frozen recipe values at run time (scheduled/manual).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedSnapshot>,
    /// Standard Kubernetes conditions (e.g. `SourcesQuiesced`, `SnapshotCreated`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    /// The last lines of the run's output, written by the mover at the terminal transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// Structured terminal-failure detail (kopia error class, stderr tail, retry hint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::common::FailureBlock>,
    /// The observed kopia-side pin state: `Some(true)` if pinned, `Some(false)` if unpinned, `None` before any pin reconcile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// Hook-execution bookkeeping so each hook list runs exactly once per Snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<HookExecutionStatus>,
    /// The CSI staging objects the run created for `copyMethod: Snapshot`/`Clone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<StagedSources>,
    /// RFC 3339 timestamp of the first reconcile where the repository was `Ready`
    /// but a `spec.preflight` check was failing. The one-shot anchor for the
    /// preflight `timeout` deadline (so the budget covers preflight only, not the
    /// earlier repository-not-Ready wait). Cleared once every preflight check passes,
    /// so a later failing episode gets a fresh budget rather than a stale anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight_since: Option<String>,
    /// Post-run cleanup bookkeeping, so each cleanup runs at most once per Snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CleanupStatus>,
    /// The mover identity recorded on the kopia snapshot itself (the
    /// `kopiur-meta` tag): the resolved effective uid/gid/fsGroup the backup ran
    /// as, plus its provenance. Produced runs stamp this at launch (from the
    /// same value written into the tag); discovered rows decode it from the tag
    /// during the catalog scan. Absent for pre-feature snapshots, foreign
    /// backups without the tag, or a tag this operator version cannot decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<crate::recorded::RecordedSnapshotMeta>,
    /// Lineage for `origin: replicated` rows: the source repository, source
    /// manifest id, and `startTime` the copy was migrated from. Written by the
    /// `SnapshotReplication` mover in the same atomic PATCH as
    /// `status.snapshot`; absent on every other origin. See [`CopiedFrom`] for
    /// why this lives on the CR rather than as kopia tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<CopiedFrom>,
}

/// Markers for the cleanups a finished run performs. Used by `Snapshot` (one-shot,
/// described below) and by `Restore`, where the marker is cleared each time a new
/// mover Job launches, because a populator restore runs once per claiming PVC.
///
/// One-shot markers for the cleanups a terminal `Snapshot` performs, mirroring
/// [`HookExecutionStatus`]: the stamp IS the idempotence, so a stamped Snapshot's
/// steady-state reconcile is a no-op forever.
///
/// This is not just tidiness. A terminal `Snapshot` is re-reconciled every 10
/// minutes for the whole retention window (the steady-state requeue), and it is
/// retained as long as the kopia snapshot it owns — months. An ungated cleanup
/// probe would therefore re-issue its GETs against the apiserver, per Snapshot,
/// forever, to re-discover that there is nothing left to clean. `pin_job_may_exist`
/// exists in the same reconciler for exactly this reason.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CleanupStatus {
    /// When the run's projected credential Secrets were reclaimed (RFC 3339);
    /// absent until the reap has run. A projected copy is only needed while a mover
    /// Job can still load it via `envFrom`, but it is owner-ref'd to this CR, which
    /// long outlives that Job — so without an explicit reap it would sit in the
    /// workload namespace holding live repository credentials until the CR is pruned
    /// (#240).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creds_reaped_at: Option<String>,
}

/// The CSI staging objects a backup created so kopia reads a point-in-time copy of the source PVC.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StagedSources {
    /// Name of the shared CSI `VolumeGroupSnapshot` this member staged from,
    /// when the recipe asked for a consistency group
    /// ([`groupBy: VolumeGroupSnapshot`](crate::snapshot_policy::GroupBy)).
    ///
    /// Recorded because the group is otherwise invisible: it deliberately
    /// carries no ownerReferences (see `io::group_staging`), so this is how an
    /// operator tells which capture a backup came from — and how `kubectl
    /// kopiur doctor` finds one that outlived its members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_group_snapshot_name: Option<String>,
    /// The resolved capture method (`Snapshot` or `Clone`) that produced this stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_method: Option<String>,
    /// Name of the `VolumeSnapshot` created from the source PVC (`copyMethod: Snapshot` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_snapshot_name: Option<String>,
    /// Name of the staged `PersistentVolumeClaim` the mover mounts in place of the live source PVC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_name: Option<String>,
    /// `true` once the stage is ready for the mover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
    /// StorageClass of the staged PVC — `spec.staging.storageClassName` when set,
    /// else the source PVC's class, else (a statically-provisioned source) the class
    /// Kopiur picked for the source's CSI driver. Pinned for observability (e.g. confirming a
    /// CephFS shallow-clone class actually took effect).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// The resolved `spec.staging.timeout` (seconds) pinned when the stage was
    /// stamped, so the running-Job staged-PVC bind watchdog never re-resolves a
    /// policy that may have been edited or deleted mid-run. `0` = wait
    /// indefinitely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging_timeout_seconds: Option<i64>,
}

/// When each hook list completed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookExecutionStatus {
    /// Whether this run owes the policy's `afterSnapshot` hooks, pinned once at
    /// launch before any `beforeSnapshot` hook runs (#829): `Armed` when the policy
    /// had `afterSnapshot` hooks then, `NotArmed` when it did not. A policy that
    /// gains hooks after launch therefore never fires them for this run. Absent on
    /// a Snapshot that never launched, or one created by an older controller
    /// (see [`crate::snapshot::post_hook_decision`] for how those are treated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_plan: Option<crate::snapshot::PostHookPlan>,
    /// When the `beforeSnapshot` list completed (RFC3339); absent until it has.
    /// Stamped at launch, together with `postPlan`, when the policy had no
    /// `beforeSnapshot` hooks then: the gate closes so a hook added while the run
    /// waits (for example on CSI staging) cannot run without its paired resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_completed_at: Option<String>,
    /// When the `afterSnapshot` list completed (RFC3339); absent until it has.
    /// Also stamped when an `Armed` run ends and its policy no longer has any
    /// `afterSnapshot` hooks (or is gone): there is nothing left to run, and the
    /// stamp keeps a later re-added hook from firing for this finished run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_completed_at: Option<String>,
}

/// Identifies the kopia snapshot a [`Snapshot`] CR owns.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    /// kopia's snapshot ID — the handle the finalizer uses to delete content.
    #[serde(rename = "kopiaSnapshotID")]
    pub kopia_snapshot_id: String,
    /// The `username@hostname:path` identity recorded for this snapshot, as `kopia
    /// snapshot list` shows it.
    pub identity: ResolvedIdentity,
    /// The kopia snapshot description (`snapshot create --description`), when
    /// one is recorded and non-empty. For discovered rows this is copied from
    /// the repository listing TRUNCATED to 1024 bytes (char-boundary-safe) —
    /// the value is foreign-writer-controlled and must never fail the CR write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Timing of a snapshot run.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotTiming {
    /// RFC3339 start time of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// RFC3339 end time of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
    /// Wall-clock duration in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<i64>,
}

/// Stats populated from kopia's JSON output.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotStats {
    /// Total logical size of the snapshot in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
    /// Bytes newly uploaded this run (after dedup/compression).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_new: Option<i64>,
    /// Count of files new since the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_new: Option<i64>,
    /// Count of files changed since the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_modified: Option<i64>,
    /// Count of files unchanged since the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_unchanged: Option<i64>,
    /// Count of source entries kopia could not read and excluded, making the snapshot incomplete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_failed: Option<i64>,
}

/// The mover Job backing a scheduled/manual `Snapshot`; absent for discovered.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    /// Name of the mover `Job`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Namespace of the mover `Job` and its staged PVC when they are not in the
    /// `Snapshot`'s own namespace: set under the repository's
    /// `execution.mode: Central`, absent otherwise. Pinned before anything is
    /// created there, so cleanup finds the objects even after the repository's
    /// `execution` is edited or the repository is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Number of attempts so far (bounded by `failurePolicy.backoffLimit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<i32>,
}

/// Frozen recipe values pinned at run time.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSnapshot {
    /// The repository this run targeted, frozen at run time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// The concrete PVCs + source paths backed up this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ResolvedSource>,
    /// The recipe's `spec.credentialProjection` as it stood for this run.
    ///
    /// The deletion path re-projects the mover's credentials, but the opt-in lives on the
    /// `SnapshotPolicy` — which a user may delete first. Pinning it here lets the finalizer
    /// honor the opt-in that was actually in force, instead of reading an absent recipe as
    /// "projection off" and blocking on a Secret that was never meant to be namespace-local
    /// (#255). Absent only on a `Snapshot` that predates the pin or never ran; a run always
    /// writes it, including `enabled: false`, so absent stays distinguishable from off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<CredentialProjection>,
    /// The kopia cache budgets this run's mover was given, resolved from
    /// `mover.cache` (percent/size/MiB and the capacity defaults) against the cache
    /// volume it mounted (#613). Absent on a `Snapshot` that predates the pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<crate::common::ResolvedCache>,
}

/// Lineage of an `origin: replicated` row: where the copy came from.
///
/// `kopia snapshot migrate` cannot stamp tags onto the migrated manifest (it
/// preserves the source manifest verbatim apart from assigning a new manifest
/// id), so the provenance a dest-side copy CR needs — which repository it was
/// copied FROM, which source manifest it corresponds to, and the `startTime`
/// migrate keys idempotency on — cannot live in the kopia repository. It lives
/// here, written by the replication mover in the same atomic status PATCH that
/// records the destination manifest (`status.snapshot.kopiaSnapshotID`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CopiedFrom {
    /// The SOURCE repository the snapshot was migrated from (the
    /// `SnapshotReplication`'s `sourceRef`, resolved at run time).
    pub repository: RepositoryRef,
    /// The kopia manifest id the snapshot had in the SOURCE repository.
    /// Migrate assigns a NEW manifest id on the destination
    /// (`status.snapshot.kopiaSnapshotID`); this is the old one, kept for
    /// cross-repository correlation.
    pub source_manifest_id: String,
    /// The snapshot's RFC3339 `startTime` — preserved verbatim by migrate and
    /// the key (together with the identity triple) both idempotent re-migration
    /// and `pruning: mirrorSource` correlate source and destination rows on.
    pub start_time: String,
    /// How many files and directories this copy lacks because kopia could not read
    /// them from the source. Found by comparing with the original, and kept here for
    /// when the source no longer has it. Absent on a complete copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable_entries: Option<u32>,
}

/// One resolved source backed up by a run — a concrete PVC and its kopia path.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSource {
    /// `namespace/name` of the PVC, as kopia sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc: Option<String>,
    /// The source path kopia recorded for this PVC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}
