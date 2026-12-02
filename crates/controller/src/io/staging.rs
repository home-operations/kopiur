//! CSI VolumeSnapshot / clone **staging** for backups (`copyMethod: Snapshot` /
//! `Clone`, ADR §3.3).
//!
//! Instead of mounting the **live** source PVC, a staged backup captures a
//! point-in-time copy and runs the mover against *that*:
//!
//! - **`Snapshot`**: create a CSI `VolumeSnapshot` of the source PVC, wait for it to be
//!   `readyToUse`, then provision a temporary "staged" PVC whose `dataSource` is the
//!   snapshot. The mover mounts the staged PVC.
//! - **`Clone`**: provision the staged PVC directly from the source PVC
//!   (`dataSource: PersistentVolumeClaim`, a CSI volume clone) — no VolumeSnapshot.
//! - **`Direct`** (and any NFS source): no staging — the caller mounts the live source.
//!
//! Staging **decouples the backup from the source node** (the staged PVC is fresh and
//! unheld, so [`super::colocation`] resolves to "no pin") and gives a point-in-time,
//! crash-consistent capture (app-consistency uses `SnapshotPolicy.spec.hooks`).
//!
//! The cluster has no typed Rust binding for `snapshot.storage.k8s.io` (those are CRDs,
//! not core API), so VolumeSnapshots are created/read as [`kube::core::DynamicObject`]s
//! (the same approach the mover uses for status patches). Every **decision** is a pure,
//! unit-tested function ([`decide_class`], [`staged_pvc_size`], [`cleanup_plan`], the
//! builders); the async wrappers do only cluster IO and return a [`StagingOutcome`] the
//! reconciler maps to status/conditions/events — so this module stays free of status
//! side effects (mirroring [`super::colocation`]).

use kube::Api;
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};

mod builders;
mod capture;
mod claim;
mod class;
mod cleanup;
mod csi;
mod messages;
mod outcome;
mod resolve;
mod staged_class;
mod wait;

pub use builders::*;
use capture::*;
use claim::*;
pub use class::*;
pub use cleanup::*;
use messages::*;
pub use outcome::*;
pub use resolve::*;
pub(crate) use staged_class::*;
pub(crate) use wait::*;

#[cfg(test)]
use csi::class_info_from;
pub(crate) use csi::{
    CsiSnapshotStatus, csi_snapshot_status, deadline_suffix, list_csi_classes, staging_deadline,
};

/// The `snapshot.storage.k8s.io` API group.
pub const SNAPSHOT_GROUP: &str = "snapshot.storage.k8s.io";
/// The well-known annotation marking the default `VolumeSnapshotClass` for a driver.
pub const DEFAULT_CLASS_ANNOTATION: &str = "snapshot.storage.kubernetes.io/is-default-class";
/// Records, on the run's own `Snapshot` CR, the StorageClass Kopiur inferred for the
/// staged PVC (statically-provisioned sources, #686), so every later reconcile of the
/// run reuses that choice instead of re-inferring from a StorageClass set that may
/// have changed mid-stage. On the CR because it is the only per-run object that
/// exists before the capture on EVERY path — a `groupBy: VolumeGroupSnapshot` member
/// owns nothing else until its staged PVC.
pub const STAGED_CLASS_ANNOTATION: &str = "kopiur.home-operations.com/staged-storage-class";
/// Marks a staged PVC whose StorageClass Kopiur inferred (rather than the user or the
/// source choosing it), so a bind timeout can say so and point at the override —
/// a class of the right driver can still be unable to restore the volume (e.g. a
/// different storage pool), and only the user can pick the right one.
pub const STAGED_CLASS_INFERRED_ANNOTATION: &str =
    "kopiur.home-operations.com/staged-storage-class-inferred";

/// `ApiResource` for `VolumeSnapshot` (namespaced).
fn volume_snapshot_ar() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(SNAPSHOT_GROUP, "v1", "VolumeSnapshot"),
        "volumesnapshots",
    )
}

/// `ApiResource` for `VolumeSnapshotClass` (cluster-scoped).
fn volume_snapshot_class_ar() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(SNAPSHOT_GROUP, "v1", "VolumeSnapshotClass"),
        "volumesnapshotclasses",
    )
}

/// `ApiResource` for `VolumeSnapshotContent` (cluster-scoped).
fn volume_snapshot_content_ar() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(SNAPSHOT_GROUP, "v1", "VolumeSnapshotContent"),
        "volumesnapshotcontents",
    )
}

/// [`volume_snapshot_ar`] for the group-staging module.
pub(crate) fn volume_snapshot_ar_pub() -> ApiResource {
    volume_snapshot_ar()
}

/// [`volume_snapshot_content_ar`] for the group-staging module.
pub(crate) fn volume_snapshot_content_ar_pub() -> ApiResource {
    volume_snapshot_content_ar()
}

pub(super) fn volume_snapshot_api(client: &kube::Client, ns: &str) -> Api<DynamicObject> {
    Api::namespaced_with(client.clone(), ns, &volume_snapshot_ar())
}

#[cfg(test)]
mod tests;
