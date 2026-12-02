//! CSI **VolumeGroupSnapshot** staging: one crash-consistent capture shared by
//! every member of a `pvcSelector` expansion (`groupBy: VolumeGroupSnapshot`).
//!
//! # What is shared and what is not
//!
//! Grouping replaces only the **capture** half of staging. Single-PVC staging
//! does: pick a class → create a `VolumeSnapshot` → wait `readyToUse` → build a
//! staged PVC from it → gate on bind. Under grouping the first three become
//! "create/wait ONE shared `VolumeGroupSnapshot`, then find *my* member
//! `VolumeSnapshot` within it", and the last two are reused byte-for-byte —
//! every member still gets its own private `<cr>-src` PVC restored from its own
//! private member snapshot.
//!
//! That is what makes this tractable. Sharing the staged PVC instead would
//! re-open #103 (reaping `-src` under an Active Job strands an unschedulable
//! replacement pod), #82 (the `Retain` PV reclaim leak), #198 (a transient
//! `status.error` must never be fatal on sight) and the CephFS bind-timeout
//! handling all at once.
//!
//! # The VolumeGroupSnapshot has no ownerReferences
//!
//! Deliberately, after rejecting every owner:
//!
//! * **The `SnapshotSchedule`** — a `kubectl kopiur snapshot now` run has none;
//!   it is long-lived so ownerRef GC would never fire and bounds nothing; and it
//!   is not in the staging path (staging must run *after* `beforeSnapshot`
//!   hooks, which is the entire point of quiescing before a capture).
//! * **A "leader" member `Snapshot`** — actively dangerous. Members are deleted
//!   on schedules the group knows nothing about (GFS prune, history prune,
//!   `kubectl delete`). Cascading GC from the leader would delete the member
//!   `VolumeSnapshot`s while siblings are still mid-CSI-restore off them.
//! * **All N as non-controller ownerRefs** — semantically ideal, but
//!   `io::apply` uses one shared field manager with `.force()`, so member B's
//!   apply strips A's ownerRef.
//! * **A new internal CR** — a ninth CRD, reconciler, finalizer and RBAC
//!   surface for a refcount already obtainable from a label LIST.
//!
//! So lifetime is governed explicitly: any member SSA-creates the group over a
//! name pinned in its own `spec.source.group` (convergent, no leader);
//! [`GROUP_LABEL`](kopiur_api::consts::GROUP_LABEL) joins members to it; and
//! [`cleanup_group_if_unused`] reaps it only when no sibling still needs it,
//! **failing closed** on a bad read. `sweep` carries the leak backstop.

use kube::Api;
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};

use kopiur_api::consts::GROUP_LABEL;

use super::child_labels;
use super::staging::{CsiSnapshotStatus, csi_snapshot_status, deadline_suffix, staging_deadline};
use crate::error::Result;

mod lifetime;
mod members;
mod stage;

pub use lifetime::*;
pub use members::*;
pub use stage::*;

/// The `groupsnapshot.storage.k8s.io` API group.
pub const GROUP_SNAPSHOT_GROUP: &str = "groupsnapshot.storage.k8s.io";

/// The served version kopiur targets, and the only one.
///
/// `v1` is the GA version. external-snapshotter serves it from 8.6. A cluster
/// that serves only `v1beta1` or `v1beta2` answers 404 here, which every caller
/// reports as "not served".
pub const GROUP_SNAPSHOT_VERSION: &str = "v1";

/// `app.kubernetes.io/component` value on a shared group object.
pub const GROUP_COMPONENT: &str = "staged-source-group";

/// `ApiResource` for `VolumeGroupSnapshot` (namespaced).
pub fn volume_group_snapshot_ar() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(
            GROUP_SNAPSHOT_GROUP,
            GROUP_SNAPSHOT_VERSION,
            "VolumeGroupSnapshot",
        ),
        "volumegroupsnapshots",
    )
}

/// `ApiResource` for `VolumeGroupSnapshotClass` (cluster-scoped).
pub fn volume_group_snapshot_class_ar() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(
            GROUP_SNAPSHOT_GROUP,
            GROUP_SNAPSHOT_VERSION,
            "VolumeGroupSnapshotClass",
        ),
        "volumegroupsnapshotclasses",
    )
}

fn vgs_api(client: &kube::Client, ns: &str) -> Api<DynamicObject> {
    Api::namespaced_with(client.clone(), ns, &volume_group_snapshot_ar())
}

// ---------------------------------------------------------------------------
// Pure builders
// ---------------------------------------------------------------------------

/// Build the shared `VolumeGroupSnapshot`.
///
/// `selector` is the policy's own `pvcSelector` label selector, passed through
/// verbatim. Note the snapshot-controller re-evaluates it **at create time**, so
/// the captured set can differ from what the expander matched moments earlier —
/// [`map_group_members`] is where that shows up, as a named per-member failure
/// rather than a silent omission.
pub fn build_volume_group_snapshot(
    name: &str,
    ns: &str,
    selector: &k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector,
    class: &str,
    group: &str,
) -> DynamicObject {
    // The GROUP_LABEL is the join key. Without it the sibling-liveness reaper
    // and the sweep backstop have nothing to select on, and the group leaks
    // forever — this object has no ownerReferences to fall back on.
    let labels = child_labels(&[
        ("app.kubernetes.io/component", GROUP_COMPONENT),
        (GROUP_LABEL, group),
    ]);
    // `DynamicObject::new` (NOT a struct literal) so `types` carries the
    // TypeMeta. A DynamicObject with `types: None` serializes a body with no
    // apiVersion/kind, and a server-side apply of that is rejected with
    // `400 invalid object type: /, Kind=` — a message that names neither the
    // object nor the missing field, and which the reconciler classifies as
    // TRANSIENT, so the member requeues forever instead of failing. Same
    // construction as `staging::build_volume_snapshot`.
    let mut obj = DynamicObject::new(name, &volume_group_snapshot_ar())
        .within(ns)
        .data(serde_json::json!({
            "spec": {
                "volumeGroupSnapshotClassName": class,
                "source": { "selector": selector },
            }
        }));
    // No ownerReferences — see the module docs.
    obj.metadata.labels = Some(labels);
    obj
}

// ---------------------------------------------------------------------------
// Readiness
// ---------------------------------------------------------------------------

/// The fields of a `VolumeGroupSnapshot` this module reasons about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VgsObservation {
    /// `status.readyToUse`.
    pub ready: bool,
    /// `status.error.message`, if any.
    pub error: Option<String>,
    /// `metadata.creationTimestamp`, the deadline anchor.
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The outcome of one group-readiness observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VgsWait {
    /// The group is `readyToUse`; resolve members and stage.
    Ready,
    /// Not ready and not past the deadline — requeue.
    Waiting(String),
    /// Terminal.
    Failed {
        /// kstatus condition reason.
        reason: &'static str,
        /// Actionable what/why/fix message.
        message: String,
    },
}

/// Decide the wait outcome for one `VolumeGroupSnapshot` observation.
///
/// A structural clone of [`super::staging::vs_wait_outcome`], preserving all
/// three of its hard-won rules:
///
/// 1. `readyToUse` wins first, over both the error and the deadline.
/// 2. A `status.error` is **never** fatal on sight (#198) — the
///    snapshot-controller sets it transiently during benign retries and clears
///    it. It is surfaced as diagnostic context inside the `Waiting` message.
/// 3. Only `created_at + timeout` fails, and a missing `created_at` is a
///    just-created read, never expired.
///
/// The deadline anchors on the **group's own** `creationTimestamp`, so all N
/// members compute the identical deadline and emit a byte-identical message
/// with no coordination — which is what makes their failure consistent and
/// keeps `patch_status_if_changed` from churning.
pub fn vgs_wait_outcome(
    obs: &VgsObservation,
    ns: &str,
    name: &str,
    class: &str,
    timeout: Option<std::time::Duration>,
    now: chrono::DateTime<chrono::Utc>,
) -> VgsWait {
    if obs.ready {
        return VgsWait::Ready;
    }
    let deadline = staging_deadline(timeout, obs.created_at);
    if !deadline.is_some_and(|d| now >= d) {
        let mut msg = format!("waiting for VolumeGroupSnapshot `{ns}/{name}` to become readyToUse");
        if let Some(err) = &obs.error {
            msg.push_str(&format!("; last error (retried automatically): {err}"));
        }
        msg.push_str(&deadline_suffix(deadline, "if still not ready"));
        return VgsWait::Waiting(msg);
    }
    let waited = kopiur_api::render_go_duration(timeout.expect("expired implies a timeout"));
    match &obs.error {
        Some(err) => VgsWait::Failed {
            reason: crate::consts::REASON_VGS_FAILED,
            message: format!(
                "VolumeGroupSnapshot `{ns}/{name}` was not readyToUse within {waited} \
                 (spec.staging.timeout, default 10m); last error: {err}. Fix: check \
                 VolumeGroupSnapshotClass `{class}` and the CSI driver, or set `groupBy: None`. \
                 The next scheduled run retries"
            ),
        },
        None => VgsWait::Failed {
            reason: crate::consts::REASON_GROUP_STAGING_TIMEOUT,
            message: format!(
                "VolumeGroupSnapshot `{ns}/{name}` was not readyToUse within {waited} \
                 (spec.staging.timeout, default 10m) and reported no error. Fix: check the CSI \
                 driver and snapshot-controller, raise spec.staging.timeout, or set \
                 `groupBy: None`. The next scheduled run retries"
            ),
        },
    }
}

/// Decide the outcome when the group IS `readyToUse` but THIS PVC's member
/// snapshot did not resolve.
///
/// Sibling rule to [`vgs_wait_outcome`]'s "an error is never fatal on sight"
/// (#198): a missing member is never fatal on sight either. The
/// snapshot-controller publishes the per-PVC member `VolumeSnapshot`s — and the
/// `status.volumeGroupSnapshotName` / `boundVolumeSnapshotContentName` bindings
/// [`resolve_group_members`] maps through — ASYNCHRONOUSLY relative to the
/// group's `readyToUse` flip, so the first reconcile after readiness can
/// observe a ready group with a partial (even empty) member map. Going terminal
/// on that sight spuriously fails the member's backup until the next scheduled
/// run (observed live twice on 2026-08-28: the multi-pvc e2e shard lost this
/// race in CI and on a fresh local cluster the same day).
///
/// The miss therefore waits on the SAME deadline the readiness wait ran on —
/// `created_at + timeout`, anchored on the group's own `creationTimestamp`, so
/// all N members stay coordination-free with byte-identical messages — and only
/// its expiry makes the miss terminal. A genuinely excluded PVC (its labels
/// stopped matching before capture, or the driver dropped it) still fails, with
/// the full story, once the deadline passes.
pub fn member_wait_outcome(
    obs: &VgsObservation,
    ns: &str,
    name: &str,
    pvc_namespace: &str,
    pvc_name: &str,
    timeout: Option<std::time::Duration>,
    now: chrono::DateTime<chrono::Utc>,
) -> GroupStage {
    let deadline = staging_deadline(timeout, obs.created_at);
    if !deadline.is_some_and(|d| now >= d) {
        let mut msg = format!(
            "VolumeGroupSnapshot `{ns}/{name}` is readyToUse, but the member snapshot for PVC \
             `{pvc_namespace}/{pvc_name}` is not visible yet (members appear asynchronously); \
             waiting"
        );
        msg.push_str(&deadline_suffix(deadline, "if it never appears"));
        return GroupStage::Waiting {
            reason: crate::consts::GROUP_STAGING_WAITING_REASON,
            message: msg,
        };
    }
    GroupStage::Failed {
        reason: crate::consts::REASON_GROUP_MEMBER_MISSING,
        message: format!(
            "VolumeGroupSnapshot `{ns}/{name}` captured no member for PVC \
             `{pvc_namespace}/{pvc_name}` before the staging deadline; its labels probably \
             stopped matching the pvcSelector, or the CSI driver excluded it. Check `kubectl -n \
             {ns} get volumegroupsnapshot {name} -o yaml`, or set `groupBy: None`. The next \
             scheduled run retries."
        ),
    }
}

/// Read the group's observable state. `None` when the object is not there yet
/// (an SSA still propagating), which the caller treats as "keep waiting".
pub async fn read_group(
    client: &kube::Client,
    ns: &str,
    name: &str,
) -> Result<Option<VgsObservation>> {
    let Some(obj) = vgs_api(client, ns).get_opt(name).await? else {
        return Ok(None);
    };
    let CsiSnapshotStatus {
        ready,
        error,
        created_at,
    } = csi_snapshot_status(&obj);
    Ok(Some(VgsObservation {
        ready,
        error,
        created_at,
    }))
}

#[cfg(test)]
mod tests;
