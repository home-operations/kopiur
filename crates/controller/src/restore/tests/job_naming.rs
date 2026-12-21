//! #887: a direct restore's mover Job name is bounded; an in-flight Job under
//! the pre-#887 name is adopted, never duplicated; and an apiserver rejection of
//! the Job is a terminal `Failed`/`MoverJobRejected`, not a silent retry.

use super::*;
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

/// Logs every request (method, path, body). A GET of a Job named `live_job`
/// answers that Job; a GET/PATCH of a Restore answers `restore`; an Event POST
/// is echoed; everything else is a 404.
fn mock(log: Log, live_job: Option<String>, restore: serde_json::Value) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let (log, live_job, restore) = (log.clone(), live_job.clone(), restore.clone());
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            log.lock()
                .expect("log")
                .push((method.clone(), path.clone(), body.clone()));
            let not_found = serde_json::json!({ "kind": "Status", "apiVersion": "v1",
                "status": "Failure", "reason": "NotFound", "code": 404 });
            let job_hit = live_job
                .as_deref()
                .is_some_and(|j| path.ends_with(&format!("/jobs/{j}")));
            let (status, out) = match method.as_str() {
                "GET" if job_hit => (
                    StatusCode::OK,
                    serde_json::json!({
                        "apiVersion": "batch/v1", "kind": "Job",
                        "metadata": { "name": live_job, "namespace": "media" },
                    }),
                ),
                "GET" | "PATCH" if path.contains("/restores/") => (StatusCode::OK, restore),
                "POST" if path.ends_with("/events") => (StatusCode::CREATED, body),
                _ => (StatusCode::NOT_FOUND, not_found),
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&out).expect("json")))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "media")
}

fn restore_named(name: &str) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": "media", "uid": "uid-r", "generation": 1 },
        "spec": {
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "data" } },
        },
        "status": { "phase": "Resolving" },
    }))
    .expect("a Restore decodes the cluster's way")
}

async fn job_name_for(name: &str, live_job: Option<String>) -> (String, Log) {
    let log: Log = Arc::default();
    let client = mock(log.clone(), live_job, serde_json::json!({}));
    let ctx = Context::test_context(client);
    let got = direct_restore_job_name(&ctx, "media", name)
        .await
        .expect("resolve the job name");
    (got, log)
}

#[tokio::test]
async fn a_restore_name_that_fits_keeps_its_job_name_and_costs_no_lookup() {
    let (got, log) = job_name_for("app", None).await;
    assert_eq!(got, "app");
    assert!(
        log.lock().unwrap().is_empty(),
        "no GET for a name that fits"
    );
}

#[tokio::test]
async fn a_67_char_restore_gets_a_bounded_job_name() {
    let name = "restore-primary-to-r2-copy-708106a99fb1e68b-88a67726-20261221120000";
    let (got, log) = job_name_for(name, None).await;
    assert!(got.len() <= kopiur_api::consts::JOB_NAME_MAX, "{got}");
    // Its old name (67) could never have been created: nothing to look up.
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_in_flight_job_under_the_legacy_name_is_adopted() {
    // 60 chars: valid as a Job name before #887, so a Job may be in flight.
    let name = "r".repeat(60);
    let (got, _) = job_name_for(&name, Some(name.clone())).await;
    assert_eq!(got, name, "the live legacy Job is tracked, not duplicated");
}

#[tokio::test]
async fn without_a_legacy_job_the_bounded_name_is_used() {
    let name = "r".repeat(60);
    let (got, log) = job_name_for(&name, None).await;
    assert_eq!(got, crate::naming::restore_job_names(&name).0);
    assert_ne!(got, name);
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1, "one GET for the legacy name: {log:?}");
    assert!(log[0].1.ends_with(&format!("/jobs/{name}")), "{log:?}");
}

#[test]
fn every_label_value_derived_from_the_restore_job_name_fits() {
    // Kubernetes copies the Job name into the pods' `job-name` label and
    // derives `<job>-pgt-0` from it (1.37 WorkloadWithJob): both must fit 63.
    for len in [1usize, 57, 58, 63, 64, 67, 100, 253] {
        let (current, _) = crate::naming::restore_job_names(&"r".repeat(len));
        assert!(current.len() <= 63, "len {len}: job-name label {current}");
        assert!(format!("{current}-pgt-0").len() <= 63, "len {len}");
    }
}

#[tokio::test]
async fn a_rejected_mover_job_marks_the_restore_failed_and_stalled() {
    let restore = restore_named("app");
    let log: Log = Arc::default();
    let client = mock(
        log.clone(),
        None,
        serde_json::to_value(&restore).expect("json"),
    );
    let ctx = Context::test_context(client.clone());
    let api: Api<Restore> = Api::namespaced(client, "media");
    let err = io::child_apply_error(
        "Job",
        "media",
        "app",
        kopiur_testkit::api_error(422, "Invalid", "metadata.name: Invalid value"),
    );
    let phase = restore.status.as_ref().and_then(|s| s.phase.as_ref());
    let action = mover_job_rejected(
        &ctx,
        &restore,
        &api,
        "app",
        phase,
        RejectedLaunchObject::MoverJob,
        &err,
    )
    .await
    .expect("the rejection is recorded");
    assert_eq!(action, Action::requeue(std::time::Duration::from_secs(600)));

    let log = log.lock().unwrap();
    let (_, _, patch) = log
        .iter()
        .find(|(m, p, _)| m == "PATCH" && p.ends_with("/restores/app/status"))
        .expect("a status PATCH");
    let status = &patch["status"];
    assert_eq!(status["phase"], "Failed");
    let conditions = status["conditions"].as_array().expect("conditions");
    let cond = |t: &str| {
        conditions
            .iter()
            .find(|c| c["type"] == t)
            .unwrap_or_else(|| panic!("{t} condition in {conditions:?}"))
    };
    assert_eq!(cond("Stalled")["status"], "True");
    assert_eq!(cond("Ready")["status"], "False");
    assert_eq!(cond("Ready")["reason"], "MoverJobRejected");
    let message = cond("Ready")["message"].as_str().unwrap_or_default();
    assert!(message.contains("Invalid value"), "{message}");
    assert!(message.contains("--name"), "{message}");
}

#[tokio::test]
async fn an_already_failed_restore_is_not_rewritten_on_a_repeat_rejection() {
    let restore = restore_named("app");
    let log: Log = Arc::default();
    let client = mock(log.clone(), None, serde_json::json!({}));
    let ctx = Context::test_context(client.clone());
    let api: Api<Restore> = Api::namespaced(client, "media");
    let err = io::child_apply_error(
        "Job",
        "media",
        "app",
        kopiur_testkit::api_error(422, "Invalid", "x"),
    );
    mover_job_rejected(
        &ctx,
        &restore,
        &api,
        "app",
        Some(&RestorePhase::Failed),
        RejectedLaunchObject::MoverJob,
        &err,
    )
    .await
    .expect("no-op");
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn a_mover_job_rejected_restore_is_never_retried() {
    let mut restore = restore_named("app");
    restore.status = serde_json::from_value(serde_json::json!({
        "phase": "Failed",
        "retry": { "attempts": 0 },
        "failure": {
            "kopiaErrorClass": "RepositoryUnavailable",
            "message": "connection refused",
            "retryRecommended": true,
            "op": "repository connect",
        },
        "conditions": [{
            "type": "Ready", "status": "False", "reason": "MoverJobRejected",
            "message": "m", "lastTransitionTime": "2026-12-01T00:00:00Z",
        }],
    }))
    .expect("status");
    assert_eq!(
        direct_retry_eligibility(&restore, chrono::Utc::now()),
        RetryEligibility::NotEligible
    );
}
