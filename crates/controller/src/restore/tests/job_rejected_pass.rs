//! #887 final review, end to end: one whole `Restore` reconcile pass against
//! a hermetic apiserver that answers the mover Job's apply with `422 Invalid`.
//!
//! With field-validation causes (the reported case: a label value over 63
//! characters) the Restore goes terminally `Failed`/`MoverJobRejected` and the
//! next pass applies nothing. Without causes (an admission-policy denial) it
//! is NOT `Failed`: a non-terminal `Stalled=True`/`ChildRejected` is surfaced
//! and the pass is retried on the structural cadence.

use super::*;
use std::sync::{Arc, Mutex};

use http::StatusCode;

/// `(method, path, body)` of every request.
type Log = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

fn restore_with_status(status: serde_json::Value) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": {
            "name": "app", "namespace": "media", "uid": "uid-r", "generation": 1,
            "resourceVersion": "7",
        },
        "spec": {
            "repository": { "name": "nas" },
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "data" } },
        },
        "status": status,
    }))
    .expect("a Restore decodes the cluster's way")
}

/// Everything one direct-restore launch reads exists and is healthy; the
/// mover Job's apply is answered with `job_apply` (a `422` body). `live` is
/// what a GET/PATCH of the Restore returns.
fn apiserver(log: Log, live: &Restore, job_apply: serde_json::Value) -> kube::Client {
    let live = serde_json::to_value(live).expect("json");
    kopiur_testkit::routed_client("media", move |req| {
        log.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone(), req.body.clone()));
        let path = req.path.as_str();
        match req.method.as_str() {
            "GET" | "PATCH" if path.contains("/restores/") => (StatusCode::OK, live.clone()),
            "GET" if path.ends_with("/repositories/nas") => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
                    "metadata": { "name": "nas", "namespace": "media", "uid": "uid-repo" },
                    "spec": {
                        "backend": { "filesystem": { "path": "/repo" } },
                        "encryption": { "passwordSecretRef": { "name": "s" } },
                    },
                    "status": { "phase": "Ready" },
                }),
            ),
            "GET" if path.ends_with("/snapshots/b") => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
                    "metadata": { "name": "b", "namespace": "media", "uid": "uid-b" },
                    "spec": { "repository": { "name": "nas" } },
                    "status": {
                        "phase": "Succeeded",
                        "snapshot": {
                            "kopiaSnapshotID": "k123",
                            "identity": {
                                "username": "app", "hostname": "media", "sourcePath": "/pvc/data",
                            },
                        },
                    },
                }),
            ),
            "GET" if path.ends_with("/secrets/s") => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "v1", "kind": "Secret",
                    "metadata": { "name": "s", "namespace": "media" },
                }),
            ),
            "GET" if path.ends_with("/persistentvolumeclaims/data") => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "v1", "kind": "PersistentVolumeClaim",
                    "metadata": { "name": "data", "namespace": "media" },
                    "spec": {
                        "accessModes": ["ReadWriteOnce"],
                        "resources": { "requests": { "storage": "1Gi" } },
                    },
                    "status": { "phase": "Bound" },
                }),
            ),
            "GET" if path.ends_with("/jobs") => (
                StatusCode::OK,
                kopiur_testkit::job_list_body::<serde_json::Value>(&[]),
            ),
            "GET" if path.ends_with("/pods") || path.ends_with("/snapshots") => {
                (StatusCode::OK, serde_json::json!({ "items": [] }))
            }
            "PATCH" if path.contains("/jobs/") => {
                (StatusCode::UNPROCESSABLE_ENTITY, job_apply.clone())
            }
            "PATCH" => (StatusCode::OK, req.body.clone()),
            "POST" => (StatusCode::CREATED, req.body.clone()),
            _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
        }
    })
}

/// One reconcile pass of `restore`; returns its result and what it sent.
async fn pass(
    restore: Restore,
    job_apply: serde_json::Value,
) -> (Result<Action>, Vec<(String, String, serde_json::Value)>) {
    let log: Log = Arc::default();
    let ctx = Context::test_context(apiserver(log.clone(), &restore, job_apply));
    let out = reconcile(Arc::new(restore), Arc::new(ctx)).await;
    let calls = log.lock().expect("log").clone();
    (out, calls)
}

fn job_applies(calls: &[(String, String, serde_json::Value)]) -> usize {
    calls
        .iter()
        .filter(|(m, p, _)| m == "PATCH" && p.contains("/jobs/"))
        .count()
}

/// The `status` of the last status PATCH that carries `conditions`.
fn last_conditions_patch(
    calls: &[(String, String, serde_json::Value)],
) -> Option<&serde_json::Value> {
    calls
        .iter()
        .rev()
        .filter(|(m, p, _)| m == "PATCH" && p.ends_with("/restores/app/status"))
        .map(|(_, _, b)| &b["status"])
        .find(|s| s["conditions"].is_array())
}

fn condition<'a>(status: &'a serde_json::Value, type_: &str) -> &'a serde_json::Value {
    status["conditions"]
        .as_array()
        .and_then(|cs| cs.iter().find(|c| c["type"] == type_))
        .unwrap_or_else(|| panic!("no {type_} condition in {status}"))
}

/// The #887 case: the Job is refused for a field of its own. The pass ends
/// (no error, so no fast retry), the Restore is `Failed` with
/// `Stalled=True`/`MoverJobRejected`, and the next pass sends no Job apply.
#[tokio::test]
async fn a_job_rejected_for_its_own_fields_fails_the_restore_for_good() {
    let rejection = kopiur_testkit::invalid_body(
        "metadata.labels: must be no more than 63 characters",
        &["spec.template.metadata.labels"],
    );
    let (out, calls) = pass(
        restore_with_status(serde_json::json!({ "phase": "Resolving" })),
        rejection.clone(),
    )
    .await;
    out.expect("a final rejection is recorded, not returned as an error");
    assert_eq!(job_applies(&calls), 1, "{calls:?}");
    let status = last_conditions_patch(&calls).expect("a status PATCH");
    assert_eq!(status["phase"], "Failed", "{status}");
    assert_eq!(condition(status, "Stalled")["status"], "True");
    assert_eq!(condition(status, "Ready")["status"], "False");
    assert_eq!(condition(status, "Ready")["reason"], "MoverJobRejected");
    let message = condition(status, "Ready")["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("63 characters"), "{message}");

    // The second pass sees what the first wrote.
    let mut failed = status.clone();
    failed["phase"] = "Failed".into();
    let (out, calls) = pass(restore_with_status(failed), rejection).await;
    out.expect("a terminal Restore only heartbeats");
    assert_eq!(
        job_applies(&calls),
        0,
        "a Failed Restore applies nothing: {calls:?}"
    );
}

/// The same `422 Invalid` WITHOUT causes is how a ValidatingAdmissionPolicy
/// denies the Job. An admin can change the policy, so the Restore must not be
/// `Failed`: the pass returns the structural error (retried every 5 minutes)
/// and a non-terminal `Stalled=True`/`ChildRejected` says why.
#[tokio::test]
async fn a_job_denied_by_an_admission_policy_does_not_fail_the_restore() {
    let (out, calls) = pass(
        restore_with_status(serde_json::json!({ "phase": "Resolving" })),
        kopiur_testkit::invalid_body("ValidatingAdmissionPolicy 'no-jobs' denied request", &[]),
    )
    .await;
    let err = out.expect_err("the rejection stays on the retry path");
    assert!(matches!(err, Error::ChildRejected { .. }), "{err:?}");
    assert_eq!(err.class(), crate::error::ErrorClass::Structural);
    assert!(
        !calls.iter().any(|(m, p, b)| m == "PATCH"
            && p.ends_with("/restores/app/status")
            && b["status"]["phase"] == "Failed"),
        "the Restore must not be marked Failed: {calls:?}"
    );
    let status = last_conditions_patch(&calls).expect("the rejection is surfaced");
    let stalled = condition(status, "Stalled");
    assert_eq!(stalled["status"], "True");
    assert_eq!(stalled["reason"], "ChildRejected");
    let message = stalled["message"].as_str().unwrap_or_default();
    assert!(message.contains("denied request"), "{message}");
    assert!(message.contains("admission policy"), "{message}");
    assert!(message.contains("clears by itself"), "{message}");
}

/// The pin records WHICH repository the snapshot is in, resolved from the
/// source, and the mover is told the same, so a finished Restore still says
/// where its data came from. It used to write every part of the pin but this.
#[tokio::test]
async fn the_pin_records_the_repository_the_source_resolved_to() {
    let mut restore = restore_with_status(serde_json::json!({ "phase": "Pending" }));
    // Derived from the Snapshot, not named by the spec.
    restore.spec.repository = None;
    let (_, calls) = pass(restore, kopiur_testkit::invalid_body("denied", &[])).await;
    let want = serde_json::json!({ "kind": "Repository", "name": "nas", "namespace": "media" });
    let pin = calls
        .iter()
        .filter(|(m, p, _)| m == "PATCH" && p.ends_with("/restores/app/status"))
        .find_map(|(_, _, b)| b["status"].get("resolved"))
        .expect("the resolution is pinned");
    assert_eq!(pin["kopiaSnapshotID"], "k123");
    assert_eq!(pin["repository"], want, "{pin}");

    let job = calls
        .iter()
        .find(|(m, p, _)| m == "PATCH" && p.contains("/jobs/"))
        .map(|(_, _, b)| b.to_string())
        .expect("the mover Job is applied");
    let config = calls
        .iter()
        .filter(|(_, p, _)| p.contains("/configmaps"))
        .map(|(_, _, b)| b.to_string())
        .collect::<String>();
    assert!(
        (job + &config).contains(
            "\\\"repository\\\":{\\\"kind\\\":\\\"Repository\\\",\\\"name\\\":\\\"nas\\\""
        ),
        "the work spec names it for a mover that resolves the snapshot itself: {config}"
    );
}
