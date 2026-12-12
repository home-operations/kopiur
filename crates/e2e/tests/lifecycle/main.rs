//! End-to-end lifecycle scenarios against a Helm-deployed operator in kind.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`, skipping gracefully without
//! a cluster. Driven by `mise run //crates/e2e:test`, which builds + loads the images,
//! installs the chart (webhook disabled — its admission logic is covered by the
//! unit/integration tiers), provisions a hostPath-backed repo PVC visible to both
//! the controller and the mover Jobs, and a source PVC pre-populated with known
//! data. Run:
//!
//! ```text
//! mise run //crates/e2e:test
//! ```
//!
//! These tests assert on real operator output: a Repository reaching Ready, a
//! Snapshot reaching Succeeded with a real kopia snapshot id, a Restore Completed,
//! schedule-driven Snapshot creation, finalizer-driven snapshot deletion, and a
//! Maintenance lease claim — across six of the nine CRDs.

#![cfg(all(unix, feature = "e2e"))]

use std::time::Duration;

use kube::api::{DeleteParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};

use k8s_openapi::api::core::v1::ServiceAccount;
use k8s_openapi::api::rbac::v1::RoleBinding;

use kopiur_api::{
    ClusterRepository, Maintenance, Repository, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule,
};
use kopiur_e2e::common::{
    condition_field, cr, retain, snapshot_json_unlabelled, snapshot_policy_json, status_json,
    wait_condition, wait_phase,
};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, annotate_namespace, apply_secret, default_timeout,
    ensure_namespace, poll_interval, scrape_controller_metrics, wait_until,
};

mod backup_lifecycle;
mod cluster_repository_server;
mod maintenance;
mod metrics;
mod mover_permissions;
mod repository_server;
mod run_outcome;
mod schedule;
mod schedule_policy_selector;
mod security_context;
mod wedged_mover;

/// The repository password Secret the chart-installed operator reads.
const CREDS_SECRET: &str = "kopia-creds";

fn repository_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": {
                "passwordSecretRef": { "name": CREDS_SECRET, "key": "KOPIA_PASSWORD" }
            },
            "create": { "enabled": true }
        }
    })
}

/// A cluster-scoped `ClusterRepository` pointing at the same hostPath repo the
/// namespaced `Repository` uses. Secret refs MUST carry an explicit namespace
/// (cluster-scoped resources can't infer one), and `allowedNamespaces` opens it
/// to the e2e namespace.
fn cluster_repository_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": {
                "passwordSecretRef": {
                    "name": CREDS_SECRET, "namespace": E2E_NAMESPACE, "key": "KOPIA_PASSWORD"
                }
            },
            "create": { "enabled": true },
            "allowedNamespaces": { "all": true }
        }
    })
}

/// Wait until a `Deployment` reports at least one available replica.
async fn wait_deployment_available(
    deps: &Api<k8s_openapi::api::apps::v1::Deployment>,
    name: &str,
) -> anyhow::Result<()> {
    wait_until(
        &format!("deployment {name} available"),
        default_timeout(),
        poll_interval(),
        || async {
            match deps.get_opt(name).await? {
                Some(d) => {
                    let available = d
                        .status
                        .as_ref()
                        .and_then(|s| s.available_replicas)
                        .unwrap_or(0);
                    Ok((available >= 1).then_some(()))
                }
                None => Ok(None),
            }
        },
    )
    .await
}

/// Compile-time guard that `Client` is reachable from this crate even when the
/// `e2e` feature gates the bodies above — keeps the dependency graph honest.
#[allow(dead_code)]
fn _type_anchor(_c: Client) {}
