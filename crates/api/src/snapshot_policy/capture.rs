//! How a source volume is captured before kopia reads it: `copyMethod`, the
//! CSI staging knobs, and multi-PVC grouping.

use crate::common::PvcAccessMode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// serde/schemars `default` for [`SnapshotPolicySpec::copy_method`] — **`Snapshot`**.
///
/// `Snapshot` (point-in-time CSI `VolumeSnapshot` staging) is the default because it
/// is **crash-consistent**: kopia reads a frozen point-in-time capture instead of a
/// live, possibly-mid-write PVC, which matters most for databases and other stateful
/// apps. It requires the CSI external-snapshotter stack plus a `VolumeSnapshotClass`
/// for the source's driver. `Direct` (read the live PVC) remains available and is the
/// right choice for non-CSI/static sources (e.g. hostPath, some NFS setups) or when the
/// snapshot stack isn't installed — set `copyMethod: Direct` explicitly to opt in. If
/// the CSI stack is missing under the `Snapshot` default, the operator fails loud: the
/// `Snapshot`/`SnapshotPolicy` status condition and Warning Event spell out exactly
/// what to install or which field to set (see `crates/controller/src/io/staging/messages.rs`).
///
/// A named fn so it backs BOTH `#[serde(default = ...)]` and `#[schemars(default = ...)]`,
/// which is what makes schemars 1 emit a real OpenAPI `default:` in the generated CRD.
pub(super) fn default_copy_method() -> CopyMethod {
    CopyMethod::Snapshot
}

/// Volume snapshot copy method. Closed enum. ADR §3.3.
///
/// ```
/// use kopiur_api::CopyMethod;
///
/// // Defaults to crash-consistent CSI VolumeSnapshot staging.
/// assert_eq!(CopyMethod::default(), CopyMethod::Snapshot);
/// // Serializes as a bare PascalCase string (no external tagging — it has no payload).
/// assert_eq!(serde_json::to_value(CopyMethod::Snapshot).unwrap(), "Snapshot");
/// assert_eq!(serde_json::to_value(CopyMethod::Direct).unwrap(), "Direct");
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum CopyMethod {
    /// Point-in-time CSI volume snapshot (the default; requires the CSI snapshot stack + a `VolumeSnapshotClass`).
    #[default]
    Snapshot,
    /// CSI volume clone of the source (opt-in; requires a cloning-capable CSI driver). Mounted per `sources[].readOnly` — read-only by default.
    Clone,
    /// Read the live PVC directly with no intermediate snapshot/clone (opt-in; works on any storage, no CSI required).
    Direct,
}

/// `SnapshotPolicy.spec.staging` — knobs for the CSI capture (`copyMethod:
/// Snapshot`/`Clone`) that runs before the mover. A sub-object so future staging
/// fields slot in without API breakage.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StagingSpec {
    /// How long each staging phase may take before the backup is failed (Go-style
    /// duration like `10m` or `1h`; default `10m`): first the staged
    /// `VolumeSnapshot` becoming `readyToUse` (measured from its creation), then —
    /// on an `Immediate`-binding StorageClass — the staged PVC binding (a fresh
    /// budget measured from the PVC's creation, covering the CSI restore/clone).
    /// A transient CSI/snapshot-controller error during either wait is retried,
    /// never fatal on its own — only this deadline fails staging. A zero duration
    /// (`0`/`0s`) waits indefinitely. Raise this for backends whose snapshots or
    /// clones take long (e.g. cloud snapshots of large volumes, CephFS full clones
    /// of small-file-heavy volumes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// StorageClass for the **staged PVC** — the temporary PVC restored from the
    /// CSI `VolumeSnapshot` (`copyMethod: Snapshot`) or cloned from the source
    /// (`copyMethod: Clone`). Absent ⇒ the staged PVC copies the source PVC's
    /// class. A statically-provisioned source whose class can't provision its CSI
    /// driver (no class, a class with no StorageClass object, or a
    /// `kubernetes.io/no-provisioner` placeholder) instead gets a StorageClass of
    /// the driver named in its bound PV — the only one, else the cluster default
    /// among several (set this field when neither exists; `copyMethod: Clone`
    /// can't stage such a source). Must belong to the **same CSI driver** as the
    /// source (staging fails fast on a mismatch). Flagship use: a rook-ceph CephFS class with
    /// `backingSnapshot: "true"`, which mounts the snapshot shallowly
    /// (metadata-only, near-instant, read-only) instead of running a full
    /// subvolume clone that can take many minutes on small-file-heavy volumes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// Access modes for the staged PVC. Empty ⇒ copy the source PVC's modes.
    /// `[ReadOnlyMany]` pairs with snapshot-backed read-only classes (e.g. CephFS
    /// `backingSnapshot`); the mover mounts the staged PVC read-only to match, and
    /// rejects it at admission if a source sets `readOnly: false` (a read-only stage
    /// cannot be mounted read-write).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_modes: Vec<PvcAccessMode>,
}

/// Multi-PVC grouping strategy. Defaults to a consistent group snapshot across
/// all PVCs; set `None` *explicitly* to accept independent per-PVC snapshots,
/// because a silent per-PVC fallback would produce inconsistent backups.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum GroupBy {
    /// Consistent group snapshot across all PVCs (default for multi-PVC).
    #[default]
    VolumeGroupSnapshot,
    /// Opt into independent per-PVC snapshots.
    None,
}

/// schemars default for `PvcSnapshotPolicy::group_by` — the consistent group
/// snapshot. Returns the field's `Option` type so schemars emits the schema
/// `default:` (`VolumeGroupSnapshot`) for `kubectl explain`.
pub(super) fn default_group_by() -> Option<GroupBy> {
    Some(GroupBy::VolumeGroupSnapshot)
}
