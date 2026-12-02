//! The CSI-object plumbing every staging wait shares — volume snapshots and
//! volume group snapshots alike: reading a snapshot object's status, the
//! staging deadline and its Waiting-message clause, and listing CSI classes.

use kube::api::ListParams;
use kube::core::{ApiResource, DynamicObject};
use kube::{Api, ResourceExt};

use super::ClassInfo;
use crate::error::{Error, Result};

/// List every object of a cluster-scoped CSI class kind (`VolumeSnapshotClass`,
/// `VolumeGroupSnapshotClass`) as [`ClassInfo`], or `None` when its API group
/// is not served (the list 404s) — absence of the stack, distinct from a
/// transient error. `default_annotation` is the kind's is-default-class key.
pub(crate) async fn list_csi_classes(
    client: &kube::Client,
    ar: &ApiResource,
    default_annotation: &str,
) -> Result<Option<Vec<ClassInfo>>> {
    let api: Api<DynamicObject> = Api::all_with(client.clone(), ar);
    match api.list(&ListParams::default()).await {
        Ok(list) => Ok(Some(
            list.items
                .iter()
                .map(|o| class_info_from(o, default_annotation))
                .collect(),
        )),
        // The CRD/API group isn't served → the stack isn't installed.
        Err(kube::Error::Api(e)) if e.code == 404 => Ok(None),
        Err(e) => Err(Error::Kube(e)),
    }
}

/// One CSI class object as [`ClassInfo`]: its `driver`, and default only when
/// `default_annotation` is exactly `"true"`. Pure.
pub(crate) fn class_info_from(obj: &DynamicObject, default_annotation: &str) -> ClassInfo {
    ClassInfo {
        driver: obj
            .data
            .get("driver")
            .and_then(|d| d.as_str())
            .unwrap_or_default()
            .to_string(),
        is_default: obj
            .annotations()
            .get(default_annotation)
            .is_some_and(|v| v == "true"),
        name: obj.name_any(),
    }
}

/// The status fields every CSI snapshot object (`VolumeSnapshot`,
/// `VolumeGroupSnapshot`) shares, as staging reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CsiSnapshotStatus {
    /// `status.readyToUse` (absent ⇒ `false`).
    pub ready: bool,
    /// `status.error.message` — possibly transient; never fatal on sight.
    pub error: Option<String>,
    /// `metadata.creationTimestamp` — the staging deadline anchor.
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Read [`CsiSnapshotStatus`] off a CSI snapshot object. Pure.
pub(crate) fn csi_snapshot_status(obj: &DynamicObject) -> CsiSnapshotStatus {
    let status = obj.data.get("status");
    CsiSnapshotStatus {
        ready: status
            .and_then(|s| s.get("readyToUse"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        error: status
            .and_then(|s| s.get("error"))
            .and_then(|e| e.get("message"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        // metadata.creationTimestamp is a k8s-openapi `Time` wrapping a jiff
        // `Timestamp`; convert via unix seconds to chrono.
        created_at: obj
            .metadata
            .creation_timestamp
            .as_ref()
            .and_then(|t| chrono::DateTime::<chrono::Utc>::from_timestamp(t.0.as_second(), 0)),
    }
}

/// A staging wait's terminal deadline: `created_at + timeout`. `None` (never
/// expires) when there is no timeout (`spec.staging.timeout: 0`), when
/// `created_at` is missing (a just-created / not-yet-persisted read), or when the
/// timeout is too large for chrono (absurd but admissible ⇒ indefinite).
pub(crate) fn staging_deadline(
    timeout: Option<std::time::Duration>,
    created_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    match (timeout, created_at) {
        (Some(t), Some(created)) => chrono::Duration::from_std(t).ok().map(|d| created + d),
        _ => None,
    }
}

/// The deadline clause every staging Waiting message ends with:
/// `"; staging fails at <RFC3339> <verb>"`, or the indefinite-wait note.
/// Deterministic per object (creationTimestamp + timeout are fixed), so the
/// condition message doesn't churn status on every reconcile.
pub(crate) fn deadline_suffix(
    deadline: Option<chrono::DateTime<chrono::Utc>>,
    verb: &str,
) -> String {
    match deadline {
        Some(d) => format!(
            "; staging fails at {} {verb}",
            d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        ),
        None => "; waiting indefinitely (spec.staging.timeout: 0)".to_string(),
    }
}
