//! Pure builders for the cluster fixtures the e2e scenarios depend on.
//!
//! Each function returns a typed `k8s-openapi` object built the cluster's way
//! (`serde_json::json!` → `serde_json::from_value`, matching the existing
//! `apply_secret`/`ensure_namespace` style and never YAML straight into
//! a typed value). They are deliberately *pure* — no cluster, no
//! IO — so they unit-test hermetically (mirrors `crates/controller/src/jobs.rs`).
//! The imperative side (apply, wait, the one-shot bucket Pod) lives in
//! [`crate::apply`] / [`crate::wait`] / [`crate::world`].

use k8s_openapi::api::core::v1::{
    ConfigMap, Namespace, PersistentVolume, PersistentVolumeClaim, Secret,
};
use serde_json::json;

mod kopia_server;
mod minio;
mod pods;
mod rbac;
mod services;
mod tls;

pub use kopia_server::{kopia_server_deployment, kopia_server_san_names, kopia_server_service};
pub use minio::{
    mc_bucket_pod, mc_tls_bucket_pod, minio_deployment, minio_service, minio_tls_deployment,
    minio_tls_san_names, minio_tls_service, mint_minio_tls_certs,
};
pub use pods::{
    MinioUserOp, SeedStep, foreign_kopia_pod, minio_user_script, one_shot_pod, repo_kopia_pod,
    sleeper_pod,
};
pub use rbac::{cluster_role_binding_for_user, role_binding_for_user};
pub use services::{
    http_echo_deployment, http_echo_service, nfs_deployment, nfs_service, sftp_deployment,
    sftp_service, webdav_deployment, webdav_service,
};
pub use tls::{ServingCerts, cert_fingerprint, mint_serving_certs};

fn from_json<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("fixture JSON deserializes into typed object")
}

/// A `Namespace`.
pub fn namespace(name: &str) -> Namespace {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Namespace",
        "metadata": { "name": name },
    }))
}

/// A statically-bound hostPath `PersistentVolume` (`storageClassName: ""` so no
/// dynamic provisioner claims it). `type: Directory` requires the dir to already
/// exist on the node — seeded by the mise `e2e-node-seed` task.
pub fn hostpath_pv(name: &str, host_path: &str, size: &str) -> PersistentVolume {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "PersistentVolume",
        "metadata": { "name": name },
        "spec": {
            "capacity": { "storage": size },
            "accessModes": ["ReadWriteOnce"],
            "storageClassName": "",
            "hostPath": { "path": host_path, "type": "Directory" },
        },
    }))
}

/// A `PersistentVolumeClaim` that binds a specific (static) PV by name.
pub fn static_pvc(ns: &str, name: &str, volume_name: &str, size: &str) -> PersistentVolumeClaim {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "accessModes": ["ReadWriteOnce"],
            "storageClassName": "",
            "volumeName": volume_name,
            "resources": { "requests": { "storage": size } },
        },
    }))
}

/// A dynamically-provisioned `PersistentVolumeClaim` (default storage class) —
/// used for the restore destination.
pub fn dynamic_pvc(ns: &str, name: &str, size: &str) -> PersistentVolumeClaim {
    from_json(json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "accessModes": ["ReadWriteOnce"],
            "resources": { "requests": { "storage": size } },
        },
    }))
}

/// A `ConfigMap` carrying plain string `data` (e.g. a CA bundle PEM).
pub fn config_map(ns: &str, name: &str, data: &[(&str, &str)]) -> ConfigMap {
    let data: serde_json::Map<String, serde_json::Value> = data
        .iter()
        .map(|(k, v)| ((*k).to_string(), json!(v)))
        .collect();
    from_json(json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": { "name": name, "namespace": ns },
        "data": data,
    }))
}

/// An `Opaque` `Secret` carrying `stringData` (server applies it base64-encoded).
pub fn opaque_secret(ns: &str, name: &str, string_data: &[(&str, &str)]) -> Secret {
    let data: serde_json::Map<String, serde_json::Value> = string_data
        .iter()
        .map(|(k, v)| ((*k).to_string(), json!(v)))
        .collect();
    from_json(json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": name, "namespace": ns },
        "type": "Opaque",
        "stringData": data,
    }))
}

#[cfg(test)]
mod tests;
