use super::*;

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};

use kube::client::Body;

use kube::runtime::watcher;

use kube::{Client, ResourceExt};

// --- fetch_* kernel: zero HTTP on a primed hit; live GET on miss/cold ---

/// A mock client that logs every request path and answers with `status` +
/// `body` (the `tower::service_fn` harness, as in `Context::test_context`).
fn logging_client(
    log: Arc<Mutex<Vec<String>>>,
    status: StatusCode,
    body: serde_json::Value,
) -> Client {
    let body = Arc::new(body);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let body = body.clone();
        async move {
            log.lock().unwrap().push(req.uri().path().to_string());
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&*body).unwrap()))
                    .unwrap(),
            )
        }
    });
    Client::new(svc, "default")
}

fn not_found_body() -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": "NotFound", "code": 404,
    })
}

fn policy_json(ns: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": ns, "uid": "uid-pol" },
        "spec": { "repository": { "name": "repo" } },
    })
}

fn policy(ns: &str, name: &str) -> SnapshotPolicy {
    serde_json::from_value(policy_json(ns, name)).expect("valid SnapshotPolicy fixture")
}

fn repository_json(ns: &str, name: &str, phase: Option<&str>) -> serde_json::Value {
    let mut v = serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": name, "namespace": ns, "uid": "uid-repo" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "pw" } },
        },
    });
    if let Some(p) = phase {
        v["status"] = serde_json::json!({ "phase": p });
    }
    v
}

fn repository(ns: &str, name: &str, phase: Option<&str>) -> Repository {
    serde_json::from_value(repository_json(ns, name, phase)).expect("valid Repository fixture")
}

fn prime_repo_store(ctx: &Context, objs: Vec<Repository>, synced: bool) {
    let (store, mut writer) = kube::runtime::reflector::store::<Repository>();
    for o in objs {
        writer.apply_watcher_event(&watcher::Event::Apply(o));
    }
    std::mem::forget(writer);
    ctx.repo_store.set(store).ok();
    ctx.repo_synced.store(synced, Ordering::Release);
}

fn cluster_repository(name: &str, phase: Option<&str>, suspend: bool) -> ClusterRepository {
    let mut v = serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "ClusterRepository",
        "metadata": { "name": name, "uid": format!("uid-crepo-{name}") },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "pw", "namespace": "kopiur-system" } },
            "allowedNamespaces": { "all": true },
        },
    });
    if let Some(p) = phase {
        v["status"] = serde_json::json!({ "phase": p });
    }
    if suspend {
        v["spec"]["suspend"] = serde_json::json!(true);
    }
    serde_json::from_value(v).expect("valid ClusterRepository fixture")
}

// --- M3: store-served Snapshot enumeration ------------------------------

fn snapshot_row(ns: &str, name: &str, labels: &[(&str, &str)]) -> Snapshot {
    let mut s: Snapshot = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": ns, "uid": format!("uid-{ns}-{name}") },
        "spec": {},
    }))
    .expect("valid Snapshot fixture");
    s.metadata.labels = Some(
        labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    );
    s
}

mod availability;
mod dispatcher_ratchet;
mod fetch_kernel;
mod live_verification;
mod snapshot_enumeration;
mod tenancy;
