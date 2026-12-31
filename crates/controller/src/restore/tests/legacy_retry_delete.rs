//! #887: a direct restore whose name is 58 to 63 characters may have a mover
//! Job in flight under the pre-#887 name (the Restore's own). The retry path
//! must act on THAT Job: counting its failure and deleting it under the
//! legacy name. Deleting the bounded name instead would 404, leave the failed
//! Job in place, and the next attempt would adopt it again, for ever.

use super::*;
use std::sync::{Arc, Mutex};

use http::StatusCode;

/// `(method, path)` of every request.
type Log = Arc<Mutex<Vec<(String, String)>>>;

/// A `Failed` direct Restore named `name`, armed for retries, whose mover
/// reported a repository outage.
fn failed_restore(name: &str) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": {
            "name": name, "namespace": "media", "uid": "uid-r", "generation": 1,
            "resourceVersion": "7",
        },
        "spec": {
            "repository": { "name": "nas" },
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "data" } },
        },
        "status": {
            "phase": "Failed",
            "retry": { "attempts": 0 },
            "failure": {
                "kopiaErrorClass": "RepositoryUnavailable",
                "message": "connection refused",
                "retryRecommended": true,
                "op": "repository connect",
            },
            "conditions": [{
                "type": "Ready", "status": "False", "reason": "MoverJobFailed",
                "message": "m", "lastTransitionTime": "2026-12-01T00:00:00Z",
            }],
        },
    }))
    .expect("a Restore decodes the cluster's way")
}

/// A FAILED Job exists under `live_job` only; the Restore answers itself;
/// deletes succeed; everything else is absent.
fn apiserver(log: Log, restore: &Restore, live_job: String) -> kube::Client {
    let restore = serde_json::to_value(restore).expect("json");
    kopiur_testkit::routed_client("media", move |req| {
        log.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone()));
        let path = req.path.as_str();
        match req.method.as_str() {
            "GET" | "PATCH" if path.contains("/restores/") => (StatusCode::OK, restore.clone()),
            "GET" if path.ends_with(&format!("/jobs/{live_job}")) => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "batch/v1", "kind": "Job",
                    "metadata": {
                        "name": live_job, "namespace": "media", "uid": "uid-job",
                        "ownerReferences": [{
                            "apiVersion": "kopiur.home-operations.com/v1alpha1",
                            "kind": "Restore", "name": "r", "uid": "uid-r", "controller": true,
                        }],
                    },
                    "status": {
                        "failed": 1,
                        "conditions": [{ "type": "Failed", "status": "True" }],
                    },
                }),
            ),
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
            "DELETE" => (
                StatusCode::OK,
                serde_json::json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }),
            ),
            "POST" => (StatusCode::CREATED, req.body.clone()),
            "PATCH" => (StatusCode::OK, req.body.clone()),
            _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
        }
    })
}

async fn job_deletes(restore_name: &str, live_job: &str) -> (Vec<String>, Vec<(String, String)>) {
    let restore = failed_restore(restore_name);
    let log: Log = Arc::default();
    let ctx = Context::test_context(apiserver(log.clone(), &restore, live_job.to_string()));
    reconcile(Arc::new(restore), Arc::new(ctx))
        .await
        .expect("the retry pass succeeds");
    let calls = log.lock().expect("log").clone();
    let deletes = calls
        .iter()
        .filter(|(m, p)| m == "DELETE" && p.contains("/jobs/"))
        .map(|(_, p)| p.clone())
        .collect();
    (deletes, calls)
}

/// A 60-character Restore with a failed, retryable Job under its LEGACY name:
/// the retry deletes that Job, by that name.
#[tokio::test]
async fn a_retry_deletes_the_failed_job_under_its_legacy_name() {
    let name = "r".repeat(60);
    let (current, legacy) = crate::naming::restore_job_names(&name);
    assert_eq!(
        legacy.as_deref(),
        Some(name.as_str()),
        "60 chars was a valid Job name"
    );
    assert_ne!(current, name, "and is not the bounded one");

    let (deletes, calls) = job_deletes(&name, &name).await;
    assert_eq!(
        deletes,
        [format!("/apis/batch/v1/namespaces/media/jobs/{name}")],
        "the adopted legacy Job is the one retried: {calls:#?}"
    );
}

/// The same Restore once its Job runs under the bounded name: the retry
/// deletes the bounded name, and never the legacy one.
#[tokio::test]
async fn a_retry_deletes_the_failed_job_under_its_bounded_name() {
    let name = "r".repeat(60);
    let (current, _) = crate::naming::restore_job_names(&name);
    let (deletes, calls) = job_deletes(&name, &current).await;
    assert_eq!(
        deletes,
        [format!("/apis/batch/v1/namespaces/media/jobs/{current}")],
        "{calls:#?}"
    );
}

/// The next attempt has not run, so the failed one's times must not stay on the
/// Restore while it waits: it would read as finished.
#[tokio::test]
async fn a_retry_clears_the_failed_attempts_timing() {
    let mut restore = failed_restore("app");
    restore.status.as_mut().unwrap().timing = Some(kopiur_api::restore::RestoreTiming {
        start_time: Some("2026-12-01T00:00:00Z".into()),
        end_time: Some("2026-12-01T00:00:05Z".into()),
    });
    let patches: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let seen = patches.clone();
    let served = serde_json::to_value(&restore).expect("json");
    let client = kopiur_testkit::routed_client("media", move |req| match req.method.as_str() {
        "PATCH" if req.path.ends_with("/restores/app/status") => {
            seen.lock().expect("log").push(req.body.clone());
            (StatusCode::OK, served.clone())
        }
        "GET" if req.path.ends_with("/restores/app") => (StatusCode::OK, served.clone()),
        "POST" | "PATCH" => (StatusCode::OK, req.body.clone()),
        _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
    });
    let ctx = Context::test_context(client);
    let _ = reconcile(Arc::new(restore), Arc::new(ctx)).await;
    let patches = patches.lock().expect("log");
    let retry = patches
        .iter()
        .map(|p| &p["status"])
        .find(|s| s["phase"] == "Pending")
        .unwrap_or_else(|| panic!("no retry patch in {patches:?}"));
    assert_eq!(
        retry.get("timing"),
        Some(&serde_json::Value::Null),
        "{retry}"
    );
}

/// `kopiur_restore_duration_seconds` is how long a restore took. A failed run
/// is timed too, and must not publish one.
#[test]
fn only_a_completed_restore_has_a_duration() {
    let mut restore = failed_restore("app");
    restore.status.as_mut().unwrap().timing = Some(kopiur_api::restore::RestoreTiming {
        start_time: Some("2026-12-01T00:00:00Z".into()),
        end_time: Some("2026-12-01T00:00:05Z".into()),
    });
    assert_eq!(recorded_restore_secs(&restore), None);
    restore.status.as_mut().unwrap().phase = Some(RestorePhase::Completed);
    assert_eq!(recorded_restore_secs(&restore), Some(5));
}
