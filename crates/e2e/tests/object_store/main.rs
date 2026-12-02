//! End-to-end object-store (S3/MinIO) scenarios against the Helm-deployed
//! operator in kind.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`, skipping gracefully without
//! a cluster. `mise run //crates/e2e:test` stands up a single-pod MinIO over plain HTTP,
//! creates the `kopiur` / `kopiur-guard` buckets, and seeds the credential
//! Secrets these tests reference. Run:
//!
//! ```text
//! mise run //crates/e2e:test
//! ```
//!
//! These assert the object-store bootstrap path end-to-end: the controller
//! launches a mover Job that connects/creates the S3 repository, the Repository
//! reaches `Ready` with a real `uniqueId`, a full backup+restore round-trips, a
//! second Repository *adopts* the existing repo (no recreate) and materializes a
//! `discovered` Snapshot from the snapshot already in the store, and a
//! wrong-password Repository ends `Failed` (the safe-create guard) without
//! recreating over the existing data.

#![cfg(all(unix, feature = "e2e"))]

use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::api::{DeleteParams, ListParams, PostParams};

use kopiur_api::{ClusterRepository, Maintenance, Repository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::common::{
    condition_field, cr, retain, snapshot_json_unlabelled, snapshot_policy_json, status_json,
    wait_phase,
};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait_until};

mod cluster_repository;
mod maintenance;
mod s3_lifecycle;

/// An S3 `Repository` pointing at the in-cluster MinIO over plain HTTP.
/// `secret` holds both `KOPIA_PASSWORD` and the `AWS_*` keys (single-secret
/// layout). `create` toggles `spec.create.enabled`.
fn s3_repository_json(name: &str, bucket: &str, secret: &str, create: bool) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": bucket,
                "endpoint": "minio.kopiur-e2e.svc.cluster.local:9000",
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": secret, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": { "name": secret, "key": "KOPIA_PASSWORD" }
            },
            "create": { "enabled": create }
        }
    })
}

/// A cluster-scoped S3 `ClusterRepository` pointing at the in-cluster MinIO. Being
/// cluster-scoped, its Secret refs MUST carry an explicit namespace (the operator
/// namespace where the credential Secret lives). `create` toggles
/// `spec.create.enabled`; `secret` selects the credential Secret (good vs. wrong
/// password).
fn s3_cluster_repository_json(
    name: &str,
    bucket: &str,
    secret: &str,
    create: bool,
) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name },
        "spec": {
            "backend": { "s3": {
                "bucket": bucket,
                "endpoint": "minio.kopiur-e2e.svc.cluster.local:9000",
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": secret, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": {
                    "name": secret, "namespace": E2E_NAMESPACE, "key": "KOPIA_PASSWORD"
                }
            },
            "create": { "enabled": create },
            "allowedNamespaces": { "all": true }
        }
    })
}
