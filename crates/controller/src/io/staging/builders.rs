//! Pure builders for the staged objects: deterministic names, the
//! `VolumeSnapshot`, the staged PVC and its `dataSource`/size, the staged-class
//! preflight, and the cleanup plan.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    PersistentVolumeClaim, PersistentVolumeClaimSpec, TypedLocalObjectReference,
    VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use kube::core::{DynamicObject, ObjectMeta};

// The shared Quantity parser: decimal (`1.5Gi`), exponent and milli sizes parse
// (up to `P`/`Pi`; kube_quantity rejects `E`/`Ei`). A hand parser that read
// `1.5Gi` as 0 undersized the staged PVC below `restoreSize`, wedging staging.
use kopiur_api::common::quantity_to_bytes;
use kopiur_api::{CopyMethod, StagingSpec};

use super::{
    REASON_STAGED_CLASS_MISMATCH, REASON_STAGED_CLASS_NOT_FOUND, SNAPSHOT_GROUP, volume_snapshot_ar,
};
use crate::io::child_labels;

/// Kubernetes object-name length cap.
pub(super) const MAX_NAME_LEN: usize = 63;

/// A deterministic child-object name `<base>-<suffix>`, bounded to 63 chars (a short
/// stable hash of the base replaces the overflow so two long Snapshot names never
/// collide). Deterministic so a crashed reconcile re-derives the **same** name and
/// never orphans or double-creates.
pub fn staged_child_name(base: &str, suffix: &str) -> String {
    let full = format!("{base}-{suffix}");
    if full.len() <= MAX_NAME_LEN {
        return full;
    }
    // Stable FNV-1a hash of the base → 8 hex chars; keep the suffix legible.
    let tag = crate::naming::short_hash(base);
    let keep = MAX_NAME_LEN - tag.len() - suffix.len() - 2; // two '-'
    format!("{}-{tag}-{suffix}", &base[..keep.min(base.len())])
}

/// The VolumeSnapshot name for a Snapshot CR.
pub fn volume_snapshot_name(snapshot_cr: &str) -> String {
    staged_child_name(snapshot_cr, "snap")
}

/// The staged-PVC name for a Snapshot CR.
pub fn staged_pvc_name(snapshot_cr: &str) -> String {
    staged_child_name(snapshot_cr, "src")
}

/// Build the `VolumeSnapshot` `DynamicObject` for `source_claim`, owner-referenced so GC
/// reaps it with the Snapshot CR and labelled managed-by. `class` (when `Some`) pins
/// `spec.volumeSnapshotClassName`.
pub fn build_volume_snapshot(
    name: &str,
    ns: &str,
    source_claim: &str,
    class: Option<&str>,
    owner: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
) -> DynamicObject {
    let mut spec = serde_json::json!({
        "source": { "persistentVolumeClaimName": source_claim },
    });
    if let Some(class) = class {
        spec["volumeSnapshotClassName"] = serde_json::Value::String(class.to_string());
    }
    let mut obj = DynamicObject::new(name, &volume_snapshot_ar())
        .within(ns)
        .data(serde_json::json!({ "spec": spec }));
    obj.metadata.owner_references = Some(vec![owner]);
    obj.metadata.labels = Some(child_labels(&[(
        "kopiur.home-operations.com/component",
        "staged-source-snapshot",
    )]));
    obj
}

/// The `dataSource` for the staged PVC: the VolumeSnapshot (`Snapshot`) or the source
/// PVC itself (`Clone`, a CSI volume clone).
pub fn data_source_for(
    copy_method: CopyMethod,
    source_pvc: &str,
    volume_snapshot: &str,
) -> TypedLocalObjectReference {
    match copy_method {
        CopyMethod::Clone => TypedLocalObjectReference {
            api_group: None,
            kind: "PersistentVolumeClaim".to_string(),
            name: source_pvc.to_string(),
        },
        // Snapshot (and any non-Direct default) stages from the VolumeSnapshot.
        _ => TypedLocalObjectReference {
            api_group: Some(SNAPSHOT_GROUP.to_string()),
            kind: "VolumeSnapshot".to_string(),
            name: volume_snapshot.to_string(),
        },
    }
}

/// The storage request for the staged PVC: the larger of the snapshot's `restoreSize`
/// (often `0`/absent) and the source PVC's request — the external-provisioner rejects a
/// staged PVC smaller than `restoreSize`. Returns the chosen `Quantity` string, or
/// `None` when neither is known (let the provisioner default).
pub fn staged_pvc_size(restore_size: Option<&str>, source_request: Option<&str>) -> Option<String> {
    let r = restore_size.and_then(quantity_to_bytes).unwrap_or(0);
    let s = source_request.and_then(quantity_to_bytes).unwrap_or(0);
    match (restore_size, source_request) {
        (None, None) => None,
        // Keep the original string of whichever is larger (preserves the unit the user
        // wrote, and avoids re-rendering bytes the provisioner then rounds).
        _ if r >= s => restore_size
            .filter(|_| r > 0)
            .map(str::to_string)
            .or_else(|| source_request.map(str::to_string)),
        _ => source_request.map(str::to_string),
    }
}

/// Build the staged PVC: `accessModes`/`storageClassName` come from the
/// `spec.staging` overrides when set, else are copied from the source PVC;
/// `volumeMode` is always copied (the mover reads files — no override exists).
/// Sets `dataSource`, requests `max(restoreSize, source)` storage, and is
/// owner-referenced + managed-by labelled.
pub fn build_staged_pvc(
    name: &str,
    ns: &str,
    source_pvc: &PersistentVolumeClaim,
    data_source: TypedLocalObjectReference,
    restore_size: Option<&str>,
    staging: Option<&StagingSpec>,
    owner: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
) -> PersistentVolumeClaim {
    let src = source_pvc.spec.clone().unwrap_or_default();
    let source_request = src
        .resources
        .as_ref()
        .and_then(|r| r.requests.as_ref())
        .and_then(|m| m.get("storage"))
        .map(|q| q.0.clone());
    let size = staged_pvc_size(restore_size, source_request.as_deref());
    let resources = size.map(|s| VolumeResourceRequirements {
        requests: Some(BTreeMap::from([("storage".to_string(), Quantity(s))])),
        limits: None,
    });
    let access_modes = staging
        .filter(|s| !s.access_modes.is_empty())
        .map(|s| {
            s.access_modes
                .iter()
                .map(|m| m.mode_str().to_string())
                .collect()
        })
        .or(src.access_modes);
    let storage_class_name = staging
        .and_then(|s| s.storage_class_name.clone())
        .or(src.storage_class_name);
    PersistentVolumeClaim {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(ns.to_string()),
            owner_references: Some(vec![owner]),
            labels: Some(child_labels(&[(
                "kopiur.home-operations.com/component",
                "staged-source",
            )])),
            ..Default::default()
        },
        spec: Some(PersistentVolumeClaimSpec {
            access_modes,
            storage_class_name,
            volume_mode: src.volume_mode,
            data_source: Some(data_source),
            resources,
            ..Default::default()
        }),
        status: None,
    }
}

/// Preflight `spec.staging.storageClassName` against the source's CSI driver.
/// **Pure** (the StorageClass read is the caller's): `override_provisioner` is the
/// override class's `provisioner` (`None` = the class does not exist);
/// `source_provisioner` is the source PVC's (`None` = unknown — e.g. a `Clone`
/// source without a class — so the mismatch check is skipped). Without this, a
/// wrong-driver override presents as an opaque bind timeout many minutes later:
/// the override class's provisioner ignores a foreign VolumeSnapshotContent/PVC
/// forever.
pub(crate) fn staged_class_preflight(
    override_class: &str,
    override_provisioner: Option<&str>,
    source_provisioner: Option<&str>,
) -> Option<(&'static str, String)> {
    let Some(op) = override_provisioner else {
        return Some((
            REASON_STAGED_CLASS_NOT_FOUND,
            format!(
                "spec.staging.storageClassName `{override_class}` does not exist. Fix: create \
                 it, use an existing class of the source's CSI driver, or remove the override. \
                 The next scheduled run (or a new Snapshot) retries"
            ),
        ));
    };
    match source_provisioner {
        Some(sp) if op != sp => Some((
            REASON_STAGED_CLASS_MISMATCH,
            format!(
                "spec.staging.storageClassName `{override_class}` uses driver `{op}`, but the \
                 source PVC uses `{sp}`, so the staged PVC would never bind. Fix: use a class of \
                 driver `{sp}`, or remove the override. The next scheduled run (or a new \
                 Snapshot) retries"
            ),
        )),
        _ => None,
    }
}

/// What cleanup must do for a staged PVC: whether its **bound** PV needs a
/// `Retain → Delete` reclaim patch before the PVC is deleted (else a `Retain`
/// StorageClass leaks the PV + backend volume), plus the bound PV name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanupPlan {
    /// The bound PV to patch `Retain → Delete` before deleting the PVC (`None` when the
    /// PVC is unbound — nothing to leak).
    pub reclaim_pv: Option<String>,
}

/// Decide the PV-reclaim step for a staged PVC. The PVC is bound iff it has a
/// `spec.volumeName`; only then can a `Retain` PV outlive it.
pub fn cleanup_plan(staged_pvc: &PersistentVolumeClaim) -> CleanupPlan {
    CleanupPlan {
        reclaim_pv: staged_pvc
            .spec
            .as_ref()
            .and_then(|s| s.volume_name.clone())
            .filter(|v| !v.is_empty()),
    }
}
