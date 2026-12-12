//! #871 I2: a mover status write that touches `conditions` upserts ONLY its own
//! condition(s) into the LIVE array (a JSON merge patch replaces arrays, so a
//! bare `[Verified]` / `[LeaseOwned]` / `[Ready]` would wipe the controller's
//! `Ready`/`Reconciling`/`Stalled`/`LastRunSucceeded`), under a
//! `resourceVersion` precondition retried on 409.

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use kube::client::Body;
use serde_json::{Value, json};

use super::super::KubeStatusReporter;
use super::super::conditions_merge::{conditions_patch_body, upsert_conditions};
use crate::workspec::TargetRef;

fn cond(type_: &str, status: &str, reason: &str, ltt: &str) -> Value {
    json!({ "type": type_, "status": status, "reason": reason, "message": "m",
            "lastTransitionTime": ltt, "observedGeneration": 0 })
}

#[test]
fn upsert_preserves_others_and_replaces_own() {
    let live = vec![
        cond("Ready", "True", "Healthy", "2026-01-01T00:00:00Z"),
        cond(
            "Verified",
            "True",
            "VerificationSucceeded",
            "2026-01-02T00:00:00Z",
        ),
        cond("Stalled", "False", "NotStalled", "2026-01-01T00:00:00Z"),
    ];
    let own = vec![cond(
        "Verified",
        "False",
        "VerificationFailed",
        "2026-02-01T00:00:00Z",
    )];
    let merged = upsert_conditions(&live, &own);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0], live[0], "Ready untouched");
    assert_eq!(merged[2], live[2], "Stalled untouched");
    assert_eq!(merged[1]["status"], "False");
    assert_eq!(merged[1]["reason"], "VerificationFailed");
    assert_eq!(
        merged[1]["lastTransitionTime"], "2026-02-01T00:00:00Z",
        "a real flip takes the new transition time"
    );
}

#[test]
fn upsert_keeps_transition_time_when_status_unchanged_and_appends_new() {
    let live = vec![cond(
        "LeaseOwned",
        "True",
        "LeaseClaimed",
        "2026-01-01T00:00:00Z",
    )];
    let own = vec![cond(
        "LeaseOwned",
        "True",
        "LeaseClaimed",
        "2026-03-03T00:00:00Z",
    )];
    let merged = upsert_conditions(&live, &own);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0]["lastTransitionTime"], "2026-01-01T00:00:00Z");
    // Absent from the live array ⇒ appended.
    let merged = upsert_conditions(&[cond("Ready", "True", "Ok", "t")], &own);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[1]["type"], "LeaseOwned");
}

#[test]
fn patch_body_carries_merged_array_and_the_precondition() {
    let body = json!({ "status": { "phase": "Failed",
        "conditions": [cond("Ready", "False", "ReplicationFailed", "t2")] } });
    let live = json!({ "conditions": [cond("Ready", "True", "Idle", "t1"),
                                      cond("Stalled", "False", "NotStalled", "t1")] });
    let out = conditions_patch_body(&body, Some(&live), Some("42")).expect("has conditions");
    assert_eq!(out["metadata"]["resourceVersion"], "42");
    assert_eq!(out["status"]["phase"], "Failed");
    let conds = out["status"]["conditions"].as_array().expect("array");
    assert_eq!(conds.len(), 2, "{conds:?}");
    assert_eq!(conds[0]["reason"], "ReplicationFailed");
    assert_eq!(conds[1]["type"], "Stalled");
    // A body without conditions needs no read-modify-write.
    assert!(
        conditions_patch_body(&json!({ "status": { "lastVerified": "x" } }), None, None).is_none()
    );
}

fn target() -> TargetRef {
    TargetRef {
        api_version: kopiur_api::consts::API_VERSION.to_string(),
        kind: "SnapshotPolicy".to_string(),
        name: "db".to_string(),
        namespace: "test-ns".to_string(),
        claim_key: None,
    }
}

/// GET answers rv "7" with a live `Ready`; the first PATCH answers 409, the
/// second 200. Records (method, body).
fn conflict_once_client(log: Arc<Mutex<Vec<(String, Value)>>>) -> kube::Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        async move {
            let method = req.method().to_string();
            let bytes = req.into_body().collect_bytes().await.unwrap_or_default();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let patches = {
                let mut l = log.lock().unwrap();
                l.push((method.clone(), body));
                l.iter().filter(|(m, _)| m == "PATCH").count()
            };
            let obj = json!({
                "apiVersion": kopiur_api::consts::API_VERSION, "kind": "SnapshotPolicy",
                "metadata": { "name": "db", "namespace": "test-ns", "resourceVersion": "7" },
                "status": { "conditions": [cond("Ready", "True", "Healthy", "t0")] },
            });
            let (code, resp) = if method == "PATCH" && patches == 1 {
                (
                    StatusCode::CONFLICT,
                    json!({ "kind": "Status", "apiVersion": "v1",
                    "status": "Failure", "reason": "Conflict", "code": 409 }),
                )
            } else {
                (StatusCode::OK, obj)
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(code)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&resp).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "test-ns")
}

#[tokio::test]
async fn conditions_write_retries_a_conflict_and_preserves_live_conditions() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let reporter = KubeStatusReporter::from_client(conflict_once_client(log.clone()), &target());
    let body = json!({ "status": { "conditions": [cond("Verified", "True", "VerificationSucceeded", "t9")] } });
    reporter
        .patch_raw(&body)
        .await
        .expect("second attempt lands");
    let seen = log.lock().unwrap().clone();
    let methods: Vec<&str> = seen.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["GET", "PATCH", "GET", "PATCH"]);
    let last = &seen[3].1;
    assert_eq!(last["metadata"]["resourceVersion"], "7");
    let types: Vec<&str> = last["status"]["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["Ready", "Verified"],
        "the controller's Ready survives"
    );
}
