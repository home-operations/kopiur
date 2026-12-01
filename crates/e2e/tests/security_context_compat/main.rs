//! End-to-end scenarios for the securityContext-compatibility pipeline (the "validate that
//! the mover can read the PVC the workload mounts" feature), against a Helm-deployed operator
//! in kind. Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; skips gracefully without a
//! cluster. Run via `mise run //crates/e2e:test`.
//!
//! Covers the surfaces that are deterministic end-to-end:
//!   1. `inheritSecurityContextFrom.pvcConsumer` — the operator auto-derives the workload
//!      pod from the source PVC and the mover Job inherits its UID/GID (no selector), with
//!      `SecurityContextCompatible=True`.
//!   2. A mismatched explicit mover UID is NOT flagged `False` up front (positive-only).
//!   3. A UID-less workload never yields `SecurityContextCompatible=True`, and says why
//!      (`InheritPinnedNoUid`). **The regression guard for the reported bug.**
//!   4. inherit + explicit merge, explicit wins on the Job, reported as `InheritOverridden`.
//!   5. inherit with no resolvable pod falls back to the explicit context (`InheritFallback`)
//!      instead of holding the run.
//!   6. `sources[].readOnly: false` (#254) reaches BOTH the pod's PVC volume source and the
//!      container volumeMount — the kubelet needs both false before it will apply `fsGroup` —
//!      and `copyMethod: Direct` without `acknowledgeLiveMutation` is denied at admission.
//!   7. A `moverDefaults.securityContext.runAsUser` (container level) cannot shadow a
//!      workload uid inherited from the POD level — the mover runs as the workload's uid and
//!      reports `InheritApplied`. **The regression guard for the cross-dimension
//!      shadowing bug (the matter-server report).**
//!
//! Why these are e2e rather than unit tests: the defect behind (3) was not in the compat
//! engine — that engine was always right — but in the controller never *calling* it. Only a
//! real reconcile against a real cluster can catch "the wiring skipped the check". (1) and
//! (2) are analogous: they assert the controller resolves real pods and stamps real
//! conditions.
//!
//! The mover's runtime readability preflight, the restore-direction predicate, the admission
//! warning, and the full compatibility truth table are covered by unit tests in
//! `kopiur-api`/`kopiur-mover`/`kopiur-controller`/`kopiur-webhook`.
//!
//! **Every scenario parks a pod on the same source claim (`e2e-src`)**, and the compat
//! assessment unions the writer UIDs of every pod mounting it — so `cleanup` deletes workload
//! pods with `grace_period=0` and waits for them to be *gone*, not merely Terminating. A
//! lingering pod leaks its UID into the next scenario's verdict.

#![cfg(all(unix, feature = "e2e"))]

// Shared ADR-0004/0005 helpers — used here for the ISOLATED per-scenario repo fixtures
// (`common::ensure_repo` + `common::repository_json`). Scenario (g) must NOT share this
// file's common `/repo` PVC: its `moverDefaults` pins uid 1000, and a repo bootstrapped
// by one uid poisons the shared kopia repo (0600 control files) for every 65532 sibling.
// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;

use kube::api::{DeleteParams, PostParams};
use kube::{Api, Client};
use serde::de::DeserializeOwned;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;

use kopiur_api::{Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod inherit;
mod pvc_consumer;
mod writable_source;

const CREDS_SECRET: &str = "kopia-creds";
const SECURITY_CONTEXT_INHERITED: &str = "SecurityContextInherited";

fn cr<T: DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("CR JSON deserializes into typed object")
}

fn repository_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": { "passwordSecretRef": { "name": CREDS_SECRET, "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    })
}

/// A labeled workload pod that mounts the shared source PVC `e2e-src`, running as `uid`
/// (with the pod `fsGroup`), so the operator's pvcConsumer/compat logic can read its identity.
fn workload_pod_json(name: &str, uid: i64, fs_group: i64) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE, "labels": { "app": name } },
        "spec": {
            "securityContext": { "fsGroup": fs_group },
            "containers": [{
                "name": "app",
                "image": "registry.k8s.io/pause:3.9",
                "securityContext": { "runAsUser": uid, "runAsGroup": uid, "runAsNonRoot": true },
                "volumeMounts": [{ "name": "src", "mountPath": "/data" }]
            }],
            "volumes": [{ "name": "src", "persistentVolumeClaim": { "claimName": "e2e-src" } }]
        }
    })
}

async fn wait_pod_running(pods: &Api<Pod>, name: &str) {
    wait_until(
        "workload pod Running",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(pods.get_opt(name).await?.filter(|p| {
                p.status
                    .as_ref()
                    .and_then(|s| s.phase.as_deref())
                    .map(|ph| ph == "Running")
                    .unwrap_or(false)
            }))
        },
    )
    .await
    .expect("workload pod should reach Running so its securityContext can be read");
}

/// Read a Snapshot's `SecurityContextInherited` condition (status + reason), waiting for it to
/// appear. Unlike `SecurityContextCompatible` this is reported only when inheritance did
/// something other than plainly work, so its presence IS the assertion.
async fn wait_inherited_condition(backups: &Api<Snapshot>, name: &str) -> (String, String) {
    wait_until(
        "SecurityContextInherited condition present",
        default_timeout(),
        poll_interval(),
        || async {
            let Some(b) = backups.get_opt(name).await? else {
                return Ok(None);
            };
            let cond = b
                .status
                .as_ref()
                .and_then(|s| {
                    s.conditions
                        .iter()
                        .find(|c| c.type_ == SECURITY_CONTEXT_INHERITED)
                })
                .map(|c| (c.status.clone(), c.reason.clone()));
            Ok(cond)
        },
    )
    .await
    .expect("the SecurityContextInherited condition should be stamped on the Snapshot")
}

fn backup_json(name: &str, policy: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": { "policyRef": { "name": policy }, "deletionPolicy": "Retain" }
    })
}

async fn cleanup(client: &Client, repo: &str, policy: &str, backup: &str, pod: &str) {
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = policies.delete(policy, &DeleteParams::default()).await;
    let _ = repos.delete(repo, &DeleteParams::default()).await;
    // Delete the workload pod with NO grace period and WAIT for it to actually be gone.
    // Every scenario here parks a pod on the SAME source claim (`e2e-src`), and the compat
    // assessment unions the writer UIDs of every pod mounting it — a still-Terminating pod is
    // returned by that LIST, so its UID would leak into the next scenario's verdict and flip a
    // `Compatible` to `Unknown`. The default 30s grace made these scenarios order-dependent.
    let _ = pods
        .delete(pod, &DeleteParams::default().grace_period(0))
        .await;
    let _ = wait_until(
        "workload pod fully gone (not just Terminating)",
        default_timeout(),
        poll_interval(),
        || async { Ok(pods.get_opt(pod).await?.is_none().then_some(())) },
    )
    .await;
}
