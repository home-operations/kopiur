//! The Gateway API `ReferenceGrant` that authorizes the cross-namespace
//! restore of a staged source.

use super::*;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};

use crate::io::child_labels;
use crate::io::staging::staged_child_name;

/// The Gateway API group `ReferenceGrant` lives in.
const GATEWAY_GROUP: &str = "gateway.networking.k8s.io";

/// The message for a cluster without the `ReferenceGrant` CRD.
pub fn reference_grant_missing_message() -> String {
    "central execution authorizes the cross-namespace snapshot restore with a Gateway API \
     `ReferenceGrant`, but `referencegrants.gateway.networking.k8s.io` (v1beta1) is not installed. \
     Fix: install the Gateway API CRDs, and grant the CSI driver's external-provisioner `get`, \
     `list`, `watch` on `referencegrants`; or remove `execution` from the ClusterRepository. The \
     next scheduled run (or a new Snapshot) retries"
        .to_string()
}

/// `ApiResource` for the Gateway API `ReferenceGrant` (namespaced). `v1beta1` is
/// the version the CSI external-provisioner reads.
pub fn reference_grant_ar() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(GATEWAY_GROUP, "v1beta1", "ReferenceGrant"),
        "referencegrants",
    )
}

/// The `ReferenceGrant` name for a `Snapshot` CR.
pub fn reference_grant_name(snapshot_cr: &str) -> String {
    staged_child_name(snapshot_cr, "grant")
}

/// Build the `ReferenceGrant` that lets PVCs of `central_ns` be filled from the
/// ONE object `source` in `ns`. It lives beside that object, owner-referenced
/// to the `Snapshot` CR so it is reaped with it.
pub fn build_reference_grant(
    name: &str,
    ns: &str,
    central_ns: &str,
    source: CrossNamespaceSource<'_>,
    owner: OwnerReference,
) -> DynamicObject {
    let mut obj = DynamicObject::new(name, &reference_grant_ar())
        .within(ns)
        .data(serde_json::json!({
            "spec": {
                "from": [{
                    "group": "",
                    "kind": "PersistentVolumeClaim",
                    "namespace": central_ns,
                }],
                "to": [{
                    "group": source.group(),
                    "kind": source.kind(),
                    "name": source.name(),
                }],
            }
        }));
    obj.metadata.owner_references = Some(vec![owner]);
    obj.metadata.labels = Some(child_labels(&[(
        "kopiur.home-operations.com/component",
        "staged-source-grant",
    )]));
    obj
}

/// The `ReferenceGrant` API in `ns`.
pub fn reference_grant_api(client: &kube::Client, ns: &str) -> Api<DynamicObject> {
    Api::namespaced_with(client.clone(), ns, &reference_grant_ar())
}
