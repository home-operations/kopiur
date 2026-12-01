//! #613: changing `mover.cache.capacity` on a `Persistent` cache used to leave the
//! existing PVC at its old size. [`ensure_cache_pvc`] now grows it (grow-only), and
//! refuses — visibly — when the StorageClass cannot expand or a shrink is asked
//! for. Driven against a mock apiserver that logs every request, so the tests
//! assert exactly which writes happen (and which never do).

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};

use k8s_openapi::api::core::v1::PersistentVolumeClaim;

use kube::Client;

use kube::client::Body;

use super::{
    CENTRAL_POLICY_UID_LABEL, CachePvcClaim, CachePvcOwner, CachePvcResize, EnsuredCachePvc,
    ResizeDirection, effective_cache_capacity, ensure_cache_pvc, resize_direction,
    storage_class_allows_expansion,
};

/// An owner in the claim's own namespace.
fn in_namespace() -> CachePvcOwner {
    CachePvcOwner::Reference(Default::default())
}

/// A `SnapshotPolicy` of another namespace, under central execution.
fn central_policy(uid: &str) -> CachePvcOwner {
    CachePvcOwner::Central {
        kind: crate::io::CentralCacheOwnerKind::SnapshotPolicy {
            repository: "shared".into(),
            source_pvc: None,
        },
        namespace: "billing".into(),
        name: "pg".into(),
        uid: uid.into(),
    }
}

fn ensured(claim: CachePvcClaim) -> EnsuredCachePvc {
    match claim {
        CachePvcClaim::Ensured(e) => e,
        other @ (CachePvcClaim::Foreign | CachePvcClaim::Terminating | CachePvcClaim::Orphaned) => {
            panic!("expected the owner's claim, got {other:?}")
        }
    }
}

/// How the mock apiserver answers the StorageClass GET.
#[derive(Clone, Copy)]
enum Sc {
    Allows,
    Forbids,
    Missing,
    Unreadable,
}

fn pvc_json(size: &str, bound: Option<&str>) -> serde_json::Value {
    let mut v = serde_json::json!({
        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": { "name": "kopiur-cache-pg", "namespace": "ns" },
        "spec": {
            "accessModes": ["ReadWriteOnce"],
            "storageClassName": "fast",
            "resources": { "requests": { "storage": size } },
        },
    });
    if let Some(b) = bound {
        v["status"] = serde_json::json!({ "phase": "Bound", "capacity": { "storage": b } });
    }
    v
}

fn status_body(code: u16) -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "message": "only dynamically provisioned pvc can be resized",
        "reason": if code == 404 { "NotFound" } else { "Forbidden" }, "code": code,
    })
}

fn storage_class(allow: bool) -> serde_json::Value {
    let mut v = serde_json::json!({
        "apiVersion": "storage.k8s.io/v1", "kind": "StorageClass",
        "metadata": { "name": "fast" }, "provisioner": "x",
    });
    if allow {
        v["allowVolumeExpansion"] = true.into();
    }
    v
}

/// The mock's answer to one request.
fn answer(
    method: &str,
    path: &str,
    body: &[u8],
    current: &str,
    sc: Sc,
    patch_refused: bool,
) -> (StatusCode, serde_json::Value) {
    match method {
        "GET" if path.ends_with("/persistentvolumeclaims/kopiur-cache-pg") => {
            (StatusCode::OK, pvc_json(current, Some(current)))
        }
        "GET" if path.ends_with("/storageclasses/fast") => match sc {
            Sc::Allows => (StatusCode::OK, storage_class(true)),
            Sc::Forbids => (StatusCode::OK, storage_class(false)),
            Sc::Missing => (StatusCode::NOT_FOUND, status_body(404)),
            Sc::Unreadable => (StatusCode::FORBIDDEN, status_body(403)),
        },
        "PATCH" if patch_refused => (StatusCode::FORBIDDEN, status_body(403)),
        "PATCH" => {
            let patch: serde_json::Value = serde_json::from_slice(body).expect("patch json");
            let to = patch["spec"]["resources"]["requests"]["storage"]
                .as_str()
                .expect("storage in patch")
                .to_string();
            // The claim's request grows; its bound capacity lags until the resize
            // completes.
            (StatusCode::OK, pvc_json(&to, Some(current)))
        }
        _ => (StatusCode::NOT_FOUND, status_body(404)),
    }
}

/// A mock apiserver: the cache PVC exists at `current` (bound at that size); the
/// StorageClass answers per `sc`; a PATCH echoes the new size, or is refused with
/// 403 when `patch_refused`. Every request is logged as `METHOD path body`.
fn apiserver(
    current: &'static str,
    sc: Sc,
    patch_refused: bool,
    log: Arc<Mutex<Vec<String>>>,
) -> Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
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
            let (status, json) = answer(&method, &path, &bytes, current, sc, patch_refused);
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&json).unwrap()))
                    .unwrap(),
            )
        }
    });
    Client::new(svc, "ns")
}

fn patches(log: &[String]) -> Vec<&String> {
    log.iter().filter(|l| l.starts_with("PATCH")).collect()
}

// --- #760: a central policy's claim lives in the operator namespace ---------

/// The `SnapshotPolicy` `billing/pg` as the API server stores it while it is
/// live: UID `uid-pg`, carrying the cleanup finalizer.
fn live_policy() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": crate::consts::API_VERSION, "kind": "SnapshotPolicy",
        "metadata": {
            "name": "pg", "namespace": "billing", "uid": "uid-pg",
            "finalizers": [crate::consts::POLICY_CLEANUP_FINALIZER],
        },
        "spec": { "repository": { "kind": "ClusterRepository", "name": "shared" } },
    })
}

/// A mock apiserver for one claim name. `stored` is the claim a GET returns
/// (`None` is a 404), `policy` is the owner (a `SnapshotPolicy` or a `Restore`)
/// a GET returns, and a
/// POST answers `post` (`201` echoes the claim with the UID `pvc-created`;
/// nothing is stored: these tests only look at what was sent). Every request
/// is logged as `METHOD path body`.
fn claim_apiserver(
    stored: Option<serde_json::Value>,
    policy: Option<serde_json::Value>,
    post: StatusCode,
    log: Arc<Mutex<Vec<String>>>,
) -> Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let (stored, policy, log) = (stored.clone(), policy.clone(), log.clone());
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
            let not_found = (StatusCode::NOT_FOUND, status_body(404));
            let (status, json) = match method.as_str() {
                "GET" if path.contains("/snapshotpolicies/") || path.contains("/restores/") => {
                    policy.map_or(not_found, |p| (StatusCode::OK, p))
                }
                "GET" if path.contains("/persistentvolumeclaims/") => {
                    stored.map_or(not_found, |c| (StatusCode::OK, c))
                }
                "GET" if path.ends_with("/storageclasses/fast") => {
                    (StatusCode::OK, storage_class(true))
                }
                "POST" if post == StatusCode::CREATED => {
                    let mut created: serde_json::Value =
                        serde_json::from_slice(&bytes).expect("posted claim json");
                    created["metadata"]["uid"] = "pvc-created".into();
                    (StatusCode::CREATED, created)
                }
                "POST" => (post, status_body(post.as_u16())),
                "PATCH" | "DELETE" => stored.map_or(not_found, |c| (StatusCode::OK, c)),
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
    });
    Client::new(svc, "kopiur-system")
}

/// `pvc_json` with the UID `pvc-stored`, marked as the central claim of the
/// policy with UID `uid`.
fn central_claim_json(size: &str, uid: &str) -> serde_json::Value {
    let mut v = pvc_json(size, Some(size));
    v["metadata"]["uid"] = "pvc-stored".into();
    v["metadata"]["labels"] = serde_json::json!({ CENTRAL_POLICY_UID_LABEL: uid });
    v
}

/// [`ensure_cache_pvc`] against [`claim_apiserver`], with the policy live.
async fn ensure_central(
    stored: Option<serde_json::Value>,
    post: StatusCode,
    owner: &CachePvcOwner,
    requested: &str,
) -> (CachePvcClaim, Vec<String>) {
    ensure_central_of(stored, Some(live_policy()), post, owner, requested).await
}

async fn ensure_central_of(
    stored: Option<serde_json::Value>,
    policy: Option<serde_json::Value>,
    post: StatusCode,
    owner: &CachePvcOwner,
    requested: &str,
) -> (CachePvcClaim, Vec<String>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = claim_apiserver(stored, policy, post, log.clone());
    let out = ensure_cache_pvc(
        &client,
        "kopiur-system",
        "kopiur-cache-pg",
        owner,
        requested,
        Some("fast"),
    )
    .await
    .expect("ensure_cache_pvc");
    let log = log.lock().unwrap().clone();
    (out, log)
}

fn writes(log: &[String]) -> Vec<&String> {
    log.iter().filter(|l| !l.starts_with("GET")).collect()
}

mod capacity_resize;
mod central_ownership;
mod central_reaping;
mod central_restore;
mod deleting_claims;
mod uid_pinning;
