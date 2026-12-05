//! The `Snapshot` CRD — a single kopia snapshot as a Kubernetes object.
//! ADR-0001 §3.4, ADR-0003 §4.5.
//!
//! Origins (canonical value lives in `status.origin`):
//! - `scheduled` — created by a `SnapshotSchedule`; spec carries `policyRef`.
//! - `manual`    — created by `kubectl create` / external automation; spec carries `policyRef`.
//! - `discovered`— materialized by the catalog scan; spec is empty/absent.
//! - `adopted`   — a discovered row re-attached to a live `SnapshotPolicy`.
//! - `replicated`— a dest-side copy CR minted by a `SnapshotReplication` run;
//!   spec carries `repository` (the destination pin) and no `policyRef`.

use crate::common::{
    DeletionPolicy, FailurePolicy, MoverSpec, PolicyRef, RepositoryRef, ScheduleDeletePolicy,
};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A single kopia snapshot represented as a Kubernetes object.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "Snapshot",
    namespaced,
    status = "SnapshotStatus",
    shortname = "kopiasnap",
    category = "kopiur",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Origin","type":"string","jsonPath":".status.origin"}"#,
    printcolumn = r#"{"name":"Snapshot","type":"string","jsonPath":".status.snapshot.kopiaSnapshotID"}"#,
    // The PVC this run covers. Blank for a single-source policy (the recipe's
    // one source IS the answer); populated for every child of a `pvcSelector`
    // expansion, where a bare `kubectl get snapshots` would otherwise show N
    // rows with the same policy and no way to tell them apart.
    printcolumn = r#"{"name":"Source","type":"string","jsonPath":".spec.source.target.pvc.name"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSpec {
    /// The `SnapshotPolicy` recipe to run; absent for `discovered` backups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_ref: Option<PolicyRef>,
    /// The ONE repository this `Snapshot` targets, pinned by value at mint
    /// time. Stamped by a multi-repository `SnapshotPolicy` fan-out (each child
    /// covers exactly one member of the policy's repository set) and by
    /// `SnapshotReplication` copy CRs (the destination repository). Absent for
    /// the legacy single-repository case, where the policy's own
    /// `spec.repository` (or, for catalog rows, the owning repository CR) is
    /// the answer — an absent pin resolves exactly as before this field
    /// existed, so pre-feature `Snapshot`s are untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// The ONE concrete source this `Snapshot` covers, when `policyRef` names a
    /// recipe whose `sources[]` expands to many — i.e. a
    /// [`pvcSelector`](crate::snapshot_policy::PvcSelector).
    ///
    /// Stamped by whoever minted the CR: a `SnapshotSchedule` fire, or
    /// `kubectl kopiur snapshot now`. Absent for the ordinary single-source
    /// case, where the policy's own `sources[0]` is the target.
    ///
    /// Absent against a *selector* policy is refused rather than guessed. The
    /// operator must never pick a PVC on the user's behalf: silently backing up
    /// one arbitrary volume out of N looks exactly like success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SnapshotSourceRef>,
    /// Free-form tags attached to the kopia snapshot manifest itself
    /// (`snapshot create --tags`), e.g. `reason: pre-upgrade` — durable in the
    /// repository, independent of this CR. Keys must be non-empty, colon-free
    /// (kopia splits on the first colon), and must not start with the reserved
    /// `kopiur` prefix; at most 10 tags, keys ≤ 63 bytes, values ≤ 256 bytes
    /// (webhook-enforced).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<BTreeMap<String, String>>,
    /// Mover Job retry and deadline limits for this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<FailurePolicy>,
    /// What happens to the kopia snapshot when this CR is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_policy: Option<DeletionPolicy>,
    /// What the schedule-deletion cascade does to this Snapshot: consulted by the
    /// finalizer ONLY when the deletion is external (not an operator prune) and the
    /// owning `SnapshotSchedule` is gone or replaced (ownerRef UID mismatch).
    /// `Retain` downgrades an effective `Delete` so the kopia snapshot survives;
    /// `Delete` lets the Snapshot's own `deletionPolicy` cascade. Stamped at
    /// creation from the schedule's `spec.deletion.onScheduleDelete`; absent
    /// (pre-upgrade Snapshots, manual/discovered Snapshots) resolves to `Retain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_schedule_delete: Option<ScheduleDeletePolicy>,
    /// Exempt this snapshot from GFS retention.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pin: bool,
    /// Free-form text recorded on the kopia snapshot manifest
    /// (`snapshot create --description`). Per-invocation by nature —
    /// scheduled/discovered `Snapshot`s never set this (no templated
    /// descriptions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 1024))]
    pub description: Option<String>,
    /// Per-run mover overrides for THIS snapshot's Job (resources, cache budgets,
    /// `securityContext`, `privilegedMode`, `ttlSecondsAfterFinished`).
    ///
    /// Layered field-wise as `repository.moverDefaults < policyRef's mover <
    /// this mover` — the highest layer that sets a field wins, and a field you
    /// omit falls through, so a partial override here can only adjust what it
    /// names. This exists so an ad-hoc one-shot (`kubectl create` before a risky
    /// change, a debug run that needs more memory or a different UID) does not
    /// require editing the shared, GitOps-managed `SnapshotPolicy` that every
    /// scheduled run also uses.
    ///
    /// Two deliberate exclusions:
    ///
    /// * `mover.cache` here is **run-scoped only**. It sets this run's kopia cache
    ///   budgets (`--content-cache-size-mb`/`--metadata-cache-size-mb`) and, when
    ///   the cache is `Ephemeral`, that Job's cache-volume `capacity` and
    ///   `storageClassName` — a generic ephemeral volume bound to this pod and
    ///   GC'd with it. What it cannot touch is anything **shared**: `cache.mode`
    ///   is policy-owned (a per-run `mode: Persistent` never mints the shared
    ///   PVC), and under `mode: Persistent` the PVC's own `capacity`/
    ///   `storageClassName` come from the policy alone, because that claim is
    ///   named per-POLICY and every sibling `Snapshot` depends on it.
    ///
    /// * `inheritSecurityContextFrom.snapshot` is restore-only and rejected here,
    ///   exactly as on `SnapshotPolicy`: a backup's identity comes from the live
    ///   workload; it is the run that *records* an identity.
    ///
    /// An elevated mover assembled here is gated by the namespace's
    /// `privileged-movers` opt-in just like a policy-level one — the gate runs on
    /// the merged result.
    ///
    /// Placement (`nodeSelector`/`tolerations`/`affinity`) here places THIS
    /// run's backup mover only. The Jobs that later pin or delete this
    /// Snapshot's kopia snapshot are batched per repository and follow the
    /// repository's `moverDefaults` alone. Under `execution.mode: Central` recipe
    /// `tolerations` are refused (the mover is an operator-namespace pod).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
}

mod hook_plan;
mod phase;
mod provenance;
mod resolve;
mod source;
mod status;

pub use hook_plan::{PostHookDecision, PostHookPlan, post_hook_decision};
pub use phase::SnapshotPhase;
pub use provenance::{Origin, PrunedBy};
pub use resolve::{effective_backup_mover, effective_repository_ref, repository_ref_for};
pub use source::{PvcTargetRef, SnapshotSourceGroup, SnapshotSourceRef, SnapshotSourceTarget};
pub use status::{
    CleanupStatus, CopiedFrom, HookExecutionStatus, JobStatus, ResolvedSnapshot, ResolvedSource,
    SnapshotInfo, SnapshotStats, SnapshotStatus, SnapshotTiming, StagedSources,
};
mod stats;

#[cfg(test)]
mod tests;
