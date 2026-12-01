use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use kube::client::Body;

use super::super::KubeStatusReporter;
use crate::workspec::TargetRef;

fn target(kind: &str) -> TargetRef {
    TargetRef {
        api_version: kopiur_api::consts::API_VERSION.to_string(),
        kind: kind.to_string(),
        name: "plex".to_string(),
        namespace: "test-ns".to_string(),
        claim_key: None,
    }
}

/// A mock client that logs every request path and answers with
/// `status` + `body` (mirrors `controller::io::cached`'s harness).
fn logging_client(
    log: Arc<Mutex<Vec<String>>>,
    status: StatusCode,
    body: serde_json::Value,
) -> kube::Client {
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
    kube::Client::new(svc, "test-ns")
}

fn not_found_body() -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": "NotFound", "code": 404,
    })
}

fn restore_with_resolved() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Restore",
        "metadata": { "name": "plex", "namespace": "test-ns", "uid": "uid-r" },
        "spec": {},
        "status": { "resolved": {
            "resolution": "Snapshot",
            "kopiaSnapshotID": "abc123",
        } },
    })
}

/// #401 regression guard: the read MUST go through the `/status`
/// subresource — that is the resource the least-privilege mover role
/// grants `get` on. The buggy code GETted the BASE resource
/// (`.../restores/plex`), which the role does not grant, and 403'd on
/// every in-Job restore resolution.
#[tokio::test]
async fn read_resolved_gets_the_status_subresource() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::OK, restore_with_resolved());
    let reporter = KubeStatusReporter::from_client(client, &target("Restore"));
    let resolved = reporter
        .read_resolved()
        .await
        .expect("read succeeds against the mock");
    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["/apis/kopiur.home-operations.com/v1alpha1/namespaces/test-ns/restores/plex/status"],
        "the read must target the status subresource, not the base resource (#401)"
    );
    assert_eq!(
        resolved
            .expect("status.resolved present")
            .kopia_snapshot_id
            .as_deref(),
        Some("abc123"),
        "the pinned snapshot id round-trips"
    );
}

/// A deleted CR (404 NotFound) is "no pin", not an error — the same
/// semantics `get_opt` gave the base-resource read.
#[tokio::test]
async fn read_resolved_maps_not_found_to_none() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log, StatusCode::NOT_FOUND, not_found_body());
    let reporter = KubeStatusReporter::from_client(client, &target("Restore"));
    let resolved = reporter
        .read_resolved()
        .await
        .expect("NotFound is not an error");
    assert!(resolved.is_none(), "a deleted CR has no pinned resolution");
}

/// A non-NotFound failure surfaces as `StatusRead` — naming the GET,
/// not a PATCH (#401's log line said "failed to PATCH" for a rejected
/// GET, which sent the reporter debugging the wrong call).
#[tokio::test]
async fn read_resolved_failure_names_the_read_not_a_patch() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let forbidden = serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": "Forbidden", "code": 403,
    });
    let client = logging_client(log, StatusCode::FORBIDDEN, forbidden);
    let reporter = KubeStatusReporter::from_client(client, &target("Restore"));
    let err = reporter
        .read_resolved()
        .await
        .expect_err("403 is a real error");
    let msg = err.to_string();
    assert!(
        msg.starts_with("could not read the status of Restore test-ns/plex"),
        "the message must name the read: {msg}"
    );
    assert!(
        !msg.contains("PATCH"),
        "a rejected GET must not be reported as a PATCH: {msg}"
    );
    // Environmental, not a kopia failure: Unknown and not retryable.
    assert_eq!(err.kopia_class(), kopiur_kopia::KopiaErrorClass::Unknown);
    assert!(!err.retry_recommended());
}

/// ClusterRepository is cluster-scoped: its status path must not carry
/// a `/namespaces/` segment (a namespaced path 404s — the latent trap
/// found while fixing #401; dead code today, guarded anyway).
#[tokio::test]
async fn cluster_scoped_target_builds_a_cluster_path() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let reporter = KubeStatusReporter::from_client(client, &target("ClusterRepository"));
    let _ = reporter.read_resolved().await;
    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["/apis/kopiur.home-operations.com/v1alpha1/clusterrepositories/plex/status"],
        "cluster-scoped kinds must not use a namespaced path"
    );
}

/// #443: a claim-scoped run reads ITS OWN pin, from
/// `status.claims.<key>.resolved`.
#[tokio::test]
async fn claim_scoped_read_resolved_reads_only_its_own_claim() {
    let body = serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Restore",
        "metadata": { "name": "plex", "namespace": "test-ns", "uid": "uid-r" },
        "spec": {},
        "status": {
            // A legacy top-level pin AND a sibling's — neither may leak
            // into this claim's answer, or the claim restores another
            // PVC's snapshot (the #443 hazard, one layer up).
            "resolved": { "resolution": "Snapshot", "kopiaSnapshotID": "legacy" },
            "claims": {
                "data-0": { "resolved": {
                    "resolution": "Snapshot", "kopiaSnapshotID": "mine",
                } },
                "data-1": { "resolved": {
                    "resolution": "Snapshot", "kopiaSnapshotID": "sibling",
                } },
            },
        },
    });
    let mut t = target("Restore");
    t.claim_key = Some("data-0".to_string());
    let log = Arc::new(Mutex::new(Vec::new()));
    let reporter =
        KubeStatusReporter::from_client(logging_client(log, StatusCode::OK, body.clone()), &t);
    assert_eq!(
        reporter
            .read_resolved()
            .await
            .expect("read succeeds")
            .expect("claim pin present")
            .kopia_snapshot_id
            .as_deref(),
        Some("mine")
    );

    // A claim with no entry yet is "no pin" — it must NOT fall back to
    // the top-level `resolved`.
    let mut t = target("Restore");
    t.claim_key = Some("data-2".to_string());
    let log = Arc::new(Mutex::new(Vec::new()));
    let reporter = KubeStatusReporter::from_client(logging_client(log, StatusCode::OK, body), &t);
    assert!(
        reporter
            .read_resolved()
            .await
            .expect("read succeeds")
            .is_none(),
        "an unpinned claim must not inherit the top-level pin"
    );
}
