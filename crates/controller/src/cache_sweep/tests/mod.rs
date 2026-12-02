use super::*;

use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::ResourceExt;

use kopiur_api::common::RepositoryKind;
use kopiur_api::{ClusterRepository, SnapshotPolicy};

use crate::io::{
    CACHE_PVC_COMPONENT, CACHE_PVC_COMPONENT_LABEL, CACHE_REPOSITORY_ANNOTATION,
    CENTRAL_POLICY_ANNOTATION, CENTRAL_POLICY_UID_LABEL, CENTRAL_RESTORE_ANNOTATION,
    CENTRAL_RESTORE_UID_LABEL,
};

fn claim(labels: serde_json::Value, annotations: serde_json::Value) -> PersistentVolumeClaim {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": {
            "name": "kopiur-cache-pg-94c57734fbfe76da", "namespace": "kopiur-system",
            "labels": labels, "annotations": annotations,
        },
    }))
    .expect("PVC")
}

fn policy(spec: serde_json::Value) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": crate::consts::API_VERSION, "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "billing", "uid": "uid-pg" },
        "spec": spec,
    }))
    .expect("SnapshotPolicy")
}

/// A single-repository policy with a sized persistent cache.
fn persistent_policy() -> SnapshotPolicy {
    policy(serde_json::json!({
        "repository": { "kind": "ClusterRepository", "name": "shared" },
        "sources": [ { "pvc": { "name": "data" } } ],
        "mover": { "cache": { "capacity": "5Gi", "mode": "Persistent" } },
    }))
}

fn cluster_repo(spec: serde_json::Value) -> ClusterRepository {
    let mut base = serde_json::json!({
        "backend": { "s3": { "bucket": "b" } },
        "encryption": { "passwordSecretRef": { "name": "creds", "namespace": "kopiur-system" } },
        "allowedNamespaces": { "all": true },
    });
    for (k, v) in spec.as_object().expect("object") {
        base[k] = v.clone();
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": crate::consts::API_VERSION, "kind": "ClusterRepository",
        "metadata": { "name": "shared" },
        "spec": base,
    }))
    .expect("ClusterRepository")
}

fn central_repo() -> ClusterRepository {
    cluster_repo(serde_json::json!({ "execution": { "mode": "Central" } }))
}

// --- one pass against a mock apiserver ----------------------------------------

/// What the mock apiserver of [`one_pass`] holds.
#[derive(Clone, Default)]
struct World {
    /// The cache claims of the operator namespace (`kopiur-system`).
    central: Vec<serde_json::Value>,
    /// The cache claims of every namespace (the drain's cluster-wide LIST).
    everywhere: Vec<serde_json::Value>,
    /// The claim `billing/kopiur-cache-pg`, when a GET by name finds it.
    predecessor: Option<serde_json::Value>,
    /// The kopiur-managed Jobs of every namespace.
    jobs: Vec<serde_json::Value>,
    /// The PVs that a `VolumeAttachment` names.
    attached: Vec<&'static str>,
}

const LONG_AGO: &str = "2020-01-01T00:00:00Z";

/// The claim the policy `billing/pg` used beside itself before its repository
/// ran centrally.
fn predecessor_claim() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": {
            "name": "kopiur-cache-pg", "namespace": "billing", "uid": "pvc-predecessor",
            "labels": { CACHE_PVC_COMPONENT_LABEL: CACHE_PVC_COMPONENT },
            "ownerReferences": [{
                "apiVersion": crate::consts::API_VERSION,
                "kind": "SnapshotPolicy", "name": "pg", "uid": "uid-pg",
            }],
        },
    })
}

fn retired(mut claim: serde_json::Value, at: &str) -> serde_json::Value {
    claim["metadata"]["annotations"][crate::io::CACHE_RETIRED_ANNOTATION] = at.into();
    claim
}

/// A kopiur mover Job in `namespace` whose pod mounts `claim`.
fn job_mounting(namespace: &str, claim: &str, conditions: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "batch/v1", "kind": "Job",
        "metadata": { "name": "mover", "namespace": namespace, "uid": "job-uid" },
        "spec": { "template": { "spec": {
            "containers": [{ "name": "mover", "image": "mover" }],
            "volumes": [
                { "name": "kopia-state", "emptyDir": {} },
                { "name": "kopia-cache", "persistentVolumeClaim": { "claimName": claim } },
            ],
        } } },
        "status": { "conditions": conditions },
    })
}

/// One pass over `world`. Returns the outcome and every request as
/// `METHOD path body`.
async fn one_pass(world: World) -> (CacheSweepOutcome, Vec<String>) {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    use std::sync::{Arc, Mutex};

    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let svc = {
        let log = log.clone();
        tower::service_fn(move |req: Request<Body>| {
            let (log, world) = (log.clone(), world.clone());
            async move {
                let method = req.method().as_str().to_string();
                let path = req.uri().path().to_string();
                let bytes = http_body_util::BodyExt::collect(req.into_body())
                    .await
                    .expect("collect request body")
                    .to_bytes();
                log.lock().unwrap().push(format!(
                    "{method} {path} {}",
                    String::from_utf8_lossy(&bytes)
                ));
                let ok = |v: serde_json::Value| (StatusCode::OK, v);
                let list = |kind: &str, items: Vec<serde_json::Value>| {
                    ok(serde_json::json!({
                        "apiVersion": "v1", "kind": kind, "metadata": {}, "items": items,
                    }))
                };
                let not_found = (
                    StatusCode::NOT_FOUND,
                    serde_json::json!({
                        "kind": "Status", "apiVersion": "v1", "status": "Failure",
                        "reason": "NotFound", "code": 404,
                    }),
                );
                let (status, json) = match (method.as_str(), path.as_str()) {
                    ("GET", "/api/v1/namespaces/kopiur-system/persistentvolumeclaims") => {
                        list("PersistentVolumeClaimList", world.central)
                    }
                    ("GET", "/api/v1/persistentvolumeclaims") => {
                        list("PersistentVolumeClaimList", world.everywhere)
                    }
                    ("GET", p) if p.ends_with("/namespaces/billing/snapshotpolicies/pg") => {
                        ok(serde_json::to_value(persistent_policy()).unwrap())
                    }
                    ("GET", p) if p.ends_with("/clusterrepositories/shared") => {
                        ok(serde_json::to_value(central_repo()).unwrap())
                    }
                    (
                        "GET",
                        "/api/v1/namespaces/billing/persistentvolumeclaims/kopiur-cache-pg",
                    ) => world.predecessor.map_or(not_found, ok),
                    ("GET", p) if p.starts_with("/apis/batch/v1/namespaces/") => {
                        let namespace = p.split('/').nth(5).unwrap_or_default().to_string();
                        let jobs = world
                            .jobs
                            .into_iter()
                            .filter(|j| j["metadata"]["namespace"] == namespace.as_str())
                            .collect();
                        list("JobList", jobs)
                    }
                    // The pods that carry the job-name label of a mover Job: one
                    // of the Job `job-uid`, and one of a Job that took its name.
                    ("GET", p) if p.ends_with("/pods") => {
                        let pod = |name: &str, job_uid: &str| {
                            serde_json::json!({
                                "metadata": {
                                    "name": name, "namespace": "billing", "uid": "pod-uid",
                                    "ownerReferences": [{
                                        "apiVersion": "batch/v1", "kind": "Job", "name": "mover",
                                        "uid": job_uid, "controller": true,
                                    }],
                                },
                            })
                        };
                        list(
                            "PodList",
                            vec![
                                pod("mover-abcde", "job-uid"),
                                pod("mover-fresh", "replacement-uid"),
                            ],
                        )
                    }
                    ("GET", "/apis/storage.k8s.io/v1/volumeattachments") => {
                        let items = world
                            .attached
                            .iter()
                            .map(|pv| {
                                serde_json::json!({
                                    "metadata": { "name": format!("csi-{pv}") },
                                    "spec": {
                                        "attacher": "csi.example.com", "nodeName": "node-a",
                                        "source": { "persistentVolumeName": pv },
                                    },
                                })
                            })
                            .collect();
                        list("VolumeAttachmentList", items)
                    }
                    ("DELETE", p) if p.contains("/pods/") => ok(serde_json::json!({
                        "apiVersion": "v1", "kind": "Pod",
                        "metadata": { "name": "deleted" },
                    })),
                    ("DELETE" | "PATCH", _) => ok(serde_json::json!({
                        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
                        "metadata": { "name": "written" },
                    })),
                    // The policy `gone`, and anything else.
                    _ => not_found,
                };
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .status(status)
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_vec(&json).unwrap()))
                        .unwrap(),
                )
            }
        })
    };
    let client = kube::Client::new(svc, "kopiur-system");
    let outcome = run_cache_sweep(&client, "kopiur-system", 0)
        .await
        .expect("the pass");
    let log = log.lock().unwrap().clone();
    (outcome, log)
}

fn with_method<'a>(log: &'a [String], method: &str) -> Vec<&'a String> {
    log.iter().filter(|l| l.starts_with(method)).collect()
}

const PREDECESSOR: &str = "/namespaces/billing/persistentvolumeclaims/kopiur-cache-pg ";

mod claim_holders;
mod ownership_decisions;
mod retirement;
