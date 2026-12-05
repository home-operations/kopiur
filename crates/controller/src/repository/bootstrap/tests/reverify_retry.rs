//! Issue #830, driven through the real mover-bootstrap pass against a recording
//! mock apiserver: a terminally-`Failed` repository is parked by its own
//! finished discovery Job, and a fresh `reverify-requested-at` token is what
//! recycles that Job so one fresh strict bootstrap runs — no spec edit, no
//! waiting out the Job TTL. Asserted for BOTH repository kinds.

use std::sync::{Arc, Mutex};

use http::StatusCode;
use kube::ResourceExt;
use kube::runtime::controller::Action;
use serde_json::{Value, json};

use crate::context::Context;
use crate::repository::bootstrap::bootstrap_via_mover;
use crate::repository::shared::RepoObject;
use crate::repository::tests::fixtures::{self, Log};

/// When the repository went terminal (its `Stalled=True` transition).
const FAILED_AT: &str = "2026-12-04T10:30:00Z";

/// The status of a once-`Ready` repository parked `Failed` on an `Unknown`
/// verdict at generation 3 — the #830 shape.
fn parked_failed_status(last_reverify_at: Option<&str>) -> Value {
    let cond = |type_: &str, status: &str| {
        json!({
            "type": type_, "status": status, "reason": "Unknown",
            "message": "kopia `repository connect` failed (class Unknown)",
            "lastTransitionTime": FAILED_AT, "observedGeneration": 3,
        })
    };
    let mut status = json!({
        "phase": "Failed",
        "observedGeneration": 3,
        "uniqueId": "u-1",
        "conditions": [cond("Bootstrapped", "False"), cond("Ready", "False"), cond("Stalled", "True")],
    });
    if let Some(at) = last_reverify_at {
        status["lastReverifyAt"] = json!(at);
    }
    status
}

/// Stamp the user's reverify annotation on `repo` (as JSON, then re-parsed).
fn with_token<R: RepoObject + serde::de::DeserializeOwned + serde::Serialize>(
    repo: &R,
    token: &str,
) -> R {
    let mut v = serde_json::to_value(repo).expect("repo json");
    v["metadata"]["annotations"] = json!({ crate::consts::REVERIFY_REQUESTED_ANNOTATION: token });
    serde_json::from_value(v).expect("repo")
}

/// The finished discovery Job a terminal park leaves behind, stamped
/// with the live generation (so it is not "stale" by the spec-edit rule).
fn failed_discovery_job(name: &str, ns: &str) -> Value {
    json!({
        "apiVersion": "batch/v1", "kind": "Job",
        "metadata": {
            "name": name, "namespace": ns,
            "annotations": { crate::consts::BOOTSTRAP_GENERATION_ANNOTATION: "3" },
        },
        "spec": { "template": { "spec": { "containers": [], "restartPolicy": "Never" } } },
        // The mover writes its verdict to the result ConfigMap and exits 0.
        "status": {
            "succeeded": 1,
            "conditions": [{ "type": "Complete", "status": "True" }],
        },
    })
}

/// The Job's result ConfigMap: the mover's verdict for an S3 endpoint that
/// closed the connection, as a pre-#831 controller saw it — class `Unknown`, so
/// the route is the terminal park (not the outage sensor). Any class that parks
/// terminal (`Unknown`, `Locked`, `AccessDenied`, …) has the same shape.
fn unknown_verdict_result(name: &str, ns: &str) -> Value {
    let result = json!({
        "success": false,
        "failure": {
            "kopiaErrorClass": "Unknown",
            "message": "kopia `repository connect s3` failed (exit code 1, class Unknown): \
                        can't connect to storage: Connection closed by foreign host",
            "exitCode": 1,
            "retryRecommended": false,
        },
    });
    json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": { "name": name, "namespace": ns },
        "data": { kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY: result.to_string() },
    })
}

/// Run one bootstrap pass for `repo`, whose discovery Job is the parked failed
/// one. Returns the pass result and the recorded request lines.
async fn one_pass<R: RepoObject>(repo: &R) -> (crate::error::Result<Action>, Vec<String>) {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let probe = fixtures::recording_client(Arc::new(Mutex::new(Vec::new())), |_, _| {
        fixtures::not_found()
    });
    let job_ns = repo
        .job_namespace(&Context::test_context(probe))
        .expect("job namespace");
    let job_name = crate::naming::discovery_job_name(&repo.name_any());
    let job = failed_discovery_job(&job_name, &job_ns);
    let cm = unknown_verdict_result(&job_name, &job_ns);
    let job_path = format!("/namespaces/{job_ns}/jobs/{job_name}");
    let cm_path = format!("/namespaces/{job_ns}/configmaps/{job_name}");
    let client = fixtures::recording_client(log.clone(), move |method, path| {
        if path.ends_with(&job_path) && method == "GET" {
            (StatusCode::OK, job.clone())
        } else if path.ends_with(&cm_path) && method == "GET" {
            (StatusCode::OK, cm.clone())
        } else if method == "DELETE" {
            (
                StatusCode::OK,
                json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }),
            )
        } else {
            fixtures::not_found()
        }
    });
    let ctx = Context::test_context(client.clone());
    let api = repo.api(&client);
    let backend = repo.any().spec_backend().clone();
    let out = bootstrap_via_mover(&ctx, repo, &repo.name_any(), &api, &backend).await;
    (out, fixtures::lines(&log))
}

fn deletes_discovery_job(lines: &[String], repo: &str) -> bool {
    let job = crate::naming::discovery_job_name(repo);
    lines
        .iter()
        .any(|l| l.starts_with("DELETE") && l.ends_with(&format!("/jobs/{job}")))
}

async fn fresh_token_recycles_the_parked_job<R>(repo: R)
where
    R: RepoObject + serde::de::DeserializeOwned + serde::Serialize,
{
    let name = repo.name_any();
    // Stamped by the user AFTER the failure, never honored.
    let repo = with_token(&repo, "2026-12-04T10:45:00Z");
    let (out, lines) = one_pass(&repo).await;
    assert!(
        deletes_discovery_job(&lines, &name),
        "{}: a fresh token must recycle the parked terminal Job; saw {lines:#?}",
        R::KIND_STR
    );
    assert_eq!(
        out.expect("pass"),
        Action::requeue(std::time::Duration::from_secs(5)),
        "{}: and come straight back to launch the strict retry",
        R::KIND_STR
    );
}

async fn no_token_or_a_stale_one_keeps_the_park<R>(repo: R)
where
    R: RepoObject + serde::de::DeserializeOwned + serde::Serialize,
{
    let name = repo.name_any();
    for (label, repo) in [
        (
            "no token",
            serde_json::from_value::<R>(serde_json::to_value(&repo).expect("json")).expect("repo"),
        ),
        // An unhonored nudge from while the repo was still Ready.
        ("stale token", with_token(&repo, "2026-12-04T10:00:00Z")),
    ] {
        let (_, lines) = one_pass(&repo).await;
        assert!(
            !deletes_discovery_job(&lines, &name),
            "{} / {label}: the terminal park must hold (it stays visible); saw {lines:#?}",
            R::KIND_STR
        );
    }
}

#[tokio::test]
async fn issue_830_a_fresh_reverify_token_retries_a_failed_repository_for_both_kinds() {
    fresh_token_recycles_the_parked_job(fixtures::namespaced(
        json!({}),
        parked_failed_status(None),
    ))
    .await;
    fresh_token_recycles_the_parked_job(fixtures::cluster(json!({}), parked_failed_status(None)))
        .await;
}

#[tokio::test]
async fn an_honored_token_does_not_retry_again_for_both_kinds() {
    // The retry's launch stamped `lastReverifyAt` = the token; its repeat
    // failure parked `Failed` again. The same token must now be inert.
    let honored = Some("2026-12-04T10:45:00Z");
    for repo in [fixtures::namespaced(
        json!({}),
        parked_failed_status(honored),
    )] {
        let repo = with_token(&repo, "2026-12-04T10:45:00Z");
        let (_, lines) = one_pass(&repo).await;
        assert!(!deletes_discovery_job(&lines, "nas"), "{lines:#?}");
    }
    let repo = with_token(
        &fixtures::cluster(json!({}), parked_failed_status(honored)),
        "2026-12-04T10:45:00Z",
    );
    let (_, lines) = one_pass(&repo).await;
    assert!(!deletes_discovery_job(&lines, "shared"), "{lines:#?}");
}

#[tokio::test]
async fn without_a_fresh_token_the_terminal_park_holds_for_both_kinds() {
    no_token_or_a_stale_one_keeps_the_park(fixtures::namespaced(
        json!({}),
        parked_failed_status(None),
    ))
    .await;
    no_token_or_a_stale_one_keeps_the_park(fixtures::cluster(
        json!({}),
        parked_failed_status(None),
    ))
    .await;
}
