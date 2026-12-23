//! A server pass with nothing to record on the repository's status reads
//! and writes nothing: the legacy-cleanup condition is rewritten from the
//! LIVE object (a GET) only when the pass's own copy shows a transition.

use std::sync::{Arc, Mutex};

use http::StatusCode;

use super::super::legacy::LegacyReap;
use super::super::reconcile::{ServerOutcome, ServerReconciled};
use super::super::settle::settle_server;
use crate::consts::{
    LEGACY_SERVER_OBJECTS_REAPED_CONDITION, LEGACY_SERVER_OBJECTS_REAPED_REASON,
    LEGACY_SERVER_REAP_FAILED_REASON,
};
use crate::error::Error;

/// `(method, path, body)` of every request.
type Log = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

/// Repository `r` with `conditions` on its status.
fn repository_json(conditions: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
        "metadata": {
            "name": "r", "namespace": "apps", "uid": "uid-repo", "generation": 2,
            "resourceVersion": "5",
        },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "s" } },
        },
        "status": { "conditions": conditions },
    })
}

fn legacy_condition(status: &str, reason: &str, message: &str) -> serde_json::Value {
    serde_json::json!([{
        "type": LEGACY_SERVER_OBJECTS_REAPED_CONDITION,
        "status": status,
        "reason": reason,
        "message": message,
        "lastTransitionTime": "2026-12-01T00:00:00Z",
    }])
}

/// Settle `reconciled` on a repository whose pass-start copy AND live object
/// carry `conditions`; returns every request the apiserver saw.
async fn settle(
    conditions: serde_json::Value,
    reconciled: ServerReconciled,
) -> Vec<(String, String, serde_json::Value)> {
    let live = repository_json(conditions);
    let repo: kopiur_api::Repository = serde_json::from_value(live.clone()).expect("repository");
    let log: Log = Arc::default();
    let seen = log.clone();
    let client = kopiur_testkit::routed_client("apps", move |req| {
        seen.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone(), req.body.clone()));
        (StatusCode::OK, live.clone())
    });
    let ctx = crate::context::Context::test_context(client.clone());
    let api: kube::Api<kopiur_api::Repository> = kube::Api::namespaced(client, "apps");
    settle_server(&ctx, &api, &repo, reconciled)
        .await
        .expect("a settled pass succeeds");
    log.lock().expect("log").clone()
}

fn clean(outcome: ServerOutcome) -> ServerReconciled {
    ServerReconciled {
        outcome,
        legacy: LegacyReap {
            rotated_password_from: None,
            unsettled: None,
        },
    }
}

/// The steady state of every repository with no web UI: nothing desired,
/// nothing observed, no legacy objects, no condition. It used to cost a live
/// repository GET per pass to find that out.
#[tokio::test]
async fn a_noop_pass_on_a_repository_without_the_condition_sends_nothing() {
    let requests = settle(serde_json::json!([]), clean(ServerOutcome::Noop)).await;
    assert!(requests.is_empty(), "no GET, no PATCH: {requests:?}");
}

/// Other conditions on the repository are not this writer's concern.
#[tokio::test]
async fn unrelated_conditions_do_not_trigger_a_read() {
    let ready = serde_json::json!([{
        "type": "Ready", "status": "True", "reason": "Ready", "message": "",
        "lastTransitionTime": "2026-12-01T00:00:00Z",
    }]);
    let requests = settle(ready, clean(ServerOutcome::Noop)).await;
    assert!(requests.is_empty(), "{requests:?}");
}

/// A condition already healed needs nothing either.
#[tokio::test]
async fn a_healed_condition_is_left_alone_without_a_read() {
    let healed = legacy_condition("True", LEGACY_SERVER_OBJECTS_REAPED_REASON, "gone");
    let requests = settle(healed, clean(ServerOutcome::Noop)).await;
    assert!(requests.is_empty(), "{requests:?}");
}

/// The sweep settled but the repository still says it failed: the heal is
/// written, from the live object.
#[tokio::test]
async fn a_pass_that_must_heal_the_condition_still_reads_and_writes() {
    let failed = legacy_condition(
        "False",
        LEGACY_SERVER_REAP_FAILED_REASON,
        "may not delete X",
    );
    let requests = settle(failed, clean(ServerOutcome::Noop)).await;
    let methods: Vec<&str> = requests.iter().map(|(m, _, _)| m.as_str()).collect();
    assert_eq!(methods, ["GET", "PATCH"], "{requests:?}");
    let (_, path, body) = &requests[1];
    assert!(path.ends_with("/repositories/r/status"), "{path}");
    let condition = &body["status"]["conditions"][0];
    assert_eq!(condition["type"], LEGACY_SERVER_OBJECTS_REAPED_CONDITION);
    assert_eq!(condition["status"], "True");
}

/// A sweep that failed is recorded on a repository that had no condition.
#[tokio::test]
async fn a_failed_sweep_still_writes_the_condition() {
    let reconciled = ServerReconciled {
        outcome: ServerOutcome::Noop,
        legacy: LegacyReap {
            rotated_password_from: None,
            unsettled: Some(Error::MissingDependency("may not delete X".into())),
        },
    };
    let requests = settle(serde_json::json!([]), reconciled).await;
    let methods: Vec<&str> = requests.iter().map(|(m, _, _)| m.as_str()).collect();
    assert_eq!(methods, ["GET", "PATCH"], "{requests:?}");
    assert_eq!(requests[1].2["status"]["conditions"][0]["status"], "False");
}
