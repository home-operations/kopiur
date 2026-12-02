//! `KubeStatusReporter::patch_raw` on the wire, through a mock client
//! (`tower::service_fn`, no cluster): the raw-body flows (Maintenance, verify,
//! replication) PATCH the `/status` subresource the mover RBAC authorizes, so
//! the request method, path and body are asserted literally.

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use kube::client::Body;

use super::super::KubeStatusReporter;
use crate::workspec::TargetRef;

/// One recorded request: method, path, and the raw body.
type Seen = (String, String, String);

fn target(kind: &str, name: &str) -> TargetRef {
    TargetRef {
        api_version: kopiur_api::consts::API_VERSION.to_string(),
        kind: kind.to_string(),
        name: name.to_string(),
        namespace: "test-ns".to_string(),
        claim_key: None,
    }
}

/// A mock client recording every request and answering `status` with an
/// empty object (or a NotFound `Status`).
fn recording_client(log: Arc<Mutex<Vec<Seen>>>, status: StatusCode) -> kube::Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = req.into_body().collect_bytes().await.unwrap_or_default();
            log.lock()
                .unwrap()
                .push((method, path, String::from_utf8_lossy(&bytes).into_owned()));
            let body = if status.is_success() {
                serde_json::json!({
                    "apiVersion": kopiur_api::consts::API_VERSION,
                    "kind": "Maintenance",
                    "metadata": { "name": "nightly", "namespace": "test-ns" },
                })
            } else {
                serde_json::json!({
                    "kind": "Status", "apiVersion": "v1", "status": "Failure",
                    "reason": "NotFound", "code": 404,
                })
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "test-ns")
}

#[tokio::test]
async fn patch_raw_targets_status_subresource_path() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let reporter = KubeStatusReporter::from_client(
        recording_client(log.clone(), StatusCode::OK),
        &target("Maintenance", "nightly"),
    );
    let body = serde_json::json!({ "status": { "conditions": [{ "type": "LeaseOwned" }] } });
    reporter.patch_raw(&body).await.expect("patch succeeds");

    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "exactly one request: {seen:?}");
    let (method, path, sent) = &seen[0];
    assert_eq!(method, "PATCH");
    assert_eq!(
        path,
        "/apis/kopiur.home-operations.com/v1alpha1/namespaces/test-ns/maintenances/nightly/status"
    );
    // The raw body goes out verbatim: no claim-key nesting, no re-shaping.
    let sent: serde_json::Value = serde_json::from_str(sent).unwrap();
    assert_eq!(sent, body);
}

#[tokio::test]
async fn patch_raw_cluster_target_uses_cluster_path() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let reporter = KubeStatusReporter::from_client(
        recording_client(log.clone(), StatusCode::OK),
        &target("ClusterRepository", "shared"),
    );
    reporter
        .patch_raw(&serde_json::json!({ "status": {} }))
        .await
        .expect("patch succeeds");
    let seen = log.lock().unwrap().clone();
    assert_eq!(
        seen[0].1,
        "/apis/kopiur.home-operations.com/v1alpha1/clusterrepositories/shared/status"
    );
}

/// A rejected PATCH is a typed `StatusPatch` naming the target — the same
/// error the claim-scoped `patch` and `pin_resolved` build.
#[tokio::test]
async fn patch_raw_failure_names_the_target() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let reporter = KubeStatusReporter::from_client(
        recording_client(log, StatusCode::NOT_FOUND),
        &target("RepositoryReplication", "offsite"),
    );
    let err = reporter
        .patch_raw(&serde_json::json!({ "status": {} }))
        .await
        .expect_err("a 404 must surface");
    match &err {
        crate::error::MoverError::StatusPatch {
            kind,
            namespace,
            name,
            ..
        } => {
            assert_eq!(kind, "RepositoryReplication");
            assert_eq!(namespace, "test-ns");
            assert_eq!(name, "offsite");
        }
        other => panic!("expected StatusPatch, got {other:?}"),
    }
}
