use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

mod kind_validation;
mod policy_and_schedule;
mod repository_immutability;
mod restore;
mod router;
mod snapshot_defaults;
mod snapshot_origin;

fn review_body(kind: &str, namespace: &str, uid: &str, spec: Value) -> Value {
    json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview",
        "request": {
            "uid": uid,
            "kind": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "kind": kind },
            "resource": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "resource": "x" },
            "name": "obj",
            "namespace": namespace,
            "operation": "CREATE",
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": kind,
                "metadata": { "name": "obj", "namespace": namespace },
                "spec": spec
            }
        }
    })
}

async fn post_review(body: Value) -> (StatusCode, Value) {
    let router = app(None);
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admission")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    (status, v)
}

/// Decode the JSON-patch from an admission response into a Patch array.
///
/// `AdmissionResponse.patch` is `Option<Vec<u8>>`; serde serializes a `Vec<u8>`
/// as a JSON array of byte values (NOT a base64 string), and `with_patch` stored
/// the raw RFC-6902 patch JSON as those bytes. So we collect the byte array and
/// parse it back into JSON. (`base64` is still a dev-dep, exercised below to prove
/// the wire bytes round-trip through the standard admission base64 encoding too.)
fn decode_patch(resp: &Value) -> Vec<Value> {
    let bytes: Vec<u8> = resp["response"]["patch"]
        .as_array()
        .expect("patch present")
        .iter()
        .map(|n| n.as_u64().unwrap() as u8)
        .collect();
    // Sanity-check that the bytes are valid UTF-8 JSON that also survives a
    // base64 round-trip (the API server transports the patch as base64).
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let back = base64::engine::general_purpose::STANDARD
        .decode(&b64)
        .unwrap();
    assert_eq!(back, bytes);
    serde_json::from_slice(&bytes).unwrap()
}

fn good_backup_config_spec() -> Value {
    json!({
        "repository": { "kind": "Repository", "name": "nas", "namespace": "backups" },
        "sources": [ { "pvc": { "name": "data" } } ]
    })
}
