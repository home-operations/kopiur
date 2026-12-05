use super::*;

use k8s_openapi::api::core::v1::{
    PersistentVolumeClaim, PersistentVolumeClaimSpec, TypedLocalObjectReference,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use kube::core::ObjectMeta;

use kopiur_api::snapshot::JobStatus;
use kopiur_api::{CopyMethod, ExecutionMode};

use crate::io::child_labels;
use crate::io::staging::SNAPSHOT_GROUP;

fn owner(uid: &str) -> OwnerReference {
    OwnerReference {
        api_version: "kopiur.home-operations.com/v1alpha1".into(),
        kind: "Snapshot".into(),
        name: "nightly".into(),
        uid: uid.into(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }
}

fn claim(
    ns: &str,
    phase: Option<&str>,
    data_source: Option<&str>,
    data_source_ref: Option<(&str, Option<&str>)>,
) -> PersistentVolumeClaim {
    serde_json::from_value(serde_json::json!({
        "metadata": { "name": "c", "namespace": ns },
        "spec": {
            "dataSource": data_source.map(|name| serde_json::json!({
                "apiGroup": SNAPSHOT_GROUP, "kind": "VolumeSnapshot", "name": name,
            })),
            "dataSourceRef": data_source_ref.map(|(name, namespace)| serde_json::json!({
                "apiGroup": SNAPSHOT_GROUP, "kind": "VolumeSnapshot",
                "name": name, "namespace": namespace,
            })),
        },
        "status": { "phase": phase },
    }))
    .unwrap()
}

mod central_restore;
mod placement;
mod policy_jobs;
mod provisioner_finalizer;
mod refusals;
mod site_selection;
mod source_classification;
mod staged_source;
