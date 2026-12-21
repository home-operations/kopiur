//! #892 final review: `record_verification_queued` is a SECOND conditions
//! writer that shares the array with the verify mover. It must build on a
//! successful live re-read (never the pass-start copy) and write under that
//! read's `resourceVersion`.

use super::verify_queue::{policy_with, queued, ready};
use super::*;

use std::sync::{Arc, Mutex};

use http::StatusCode;

/// `(method, path, body)` of every request.
type Seen = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

/// The live policy, as a GET answers it, at `resource_version`.
fn live_policy(resource_version: &str) -> serde_json::Value {
    let mut live = serde_json::to_value(policy_with(ready())).expect("policy");
    live["metadata"]["resourceVersion"] = resource_version.into();
    live
}

fn status_body(code: u16, reason: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": reason, "code": code, "message": reason,
    })
}

/// Run `record_verification_queued(Queued)` for a pass that started on a
/// `Ready`-only policy, against `route`; returns its result and the requests.
async fn record_queued<F>(
    route: F,
) -> (
    crate::error::Result<()>,
    Vec<(String, String, serde_json::Value)>,
)
where
    F: Fn(&kopiur_testkit::SeenRequest) -> (StatusCode, serde_json::Value) + Send + Sync + 'static,
{
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let client = kopiur_testkit::routed_client("ns", move |req| {
        log.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone(), req.body.clone()));
        route(req)
    });
    let ctx = crate::context::Context::test_context(client.clone());
    let policy = policy_with(ready());
    let pass = crate::snapshot_policy::reconcile::PolicyPass::new(
        &ctx,
        &policy,
        kube::Api::namespaced(client, "ns"),
        "ns".into(),
        "pg".into(),
    );
    let out = super::super::verify_queue::record_verification_queued(&pass, &queued()).await;
    let calls = seen.lock().expect("log").clone();
    (out, calls)
}

fn status_patches(calls: &[(String, String, serde_json::Value)]) -> Vec<&serde_json::Value> {
    calls
        .iter()
        .filter(|(m, p, _)| m == "PATCH" && p.ends_with("/snapshotpolicies/pg/status"))
        .map(|(_, _, b)| b)
        .collect()
}

/// F4: the live re-read fails. Falling back to the pass-start conditions and
/// patching the whole array from them would undo this pass's own main status
/// patch, so NO conditions patch is sent and the error is returned (the
/// reconcile retries).
#[tokio::test]
async fn a_failed_reread_sends_no_conditions_patch() {
    let (out, calls) = record_queued(|req| match req.method.as_str() {
        "GET" => (
            StatusCode::INTERNAL_SERVER_ERROR,
            status_body(500, "InternalError"),
        ),
        _ => (StatusCode::OK, req.body.clone()),
    })
    .await;
    let err = out.expect_err("the re-read failed");
    assert_eq!(err.api_code(), Some(500), "{err:?}");
    assert!(status_patches(&calls).is_empty(), "{calls:?}");
    assert!(
        !calls
            .iter()
            .any(|(m, p, _)| m == "POST" && p.ends_with("/events")),
        "no write, so no announcement: {calls:?}"
    );
}

/// F13: the write is conditional on the `resourceVersion` it was built from,
/// so a `Verified` the verify mover upserts between the read and the write
/// makes the apiserver refuse it instead of being erased.
#[tokio::test]
async fn the_write_is_guarded_by_the_resource_version_it_read() {
    let (out, calls) = record_queued(|req| match req.method.as_str() {
        "GET" => (StatusCode::OK, live_policy("41")),
        _ => (StatusCode::OK, live_policy("42")),
    })
    .await;
    out.expect("record");
    let patches = status_patches(&calls);
    assert_eq!(patches.len(), 1, "{calls:?}");
    assert_eq!(patches[0]["metadata"]["resourceVersion"], "41");
}

/// F13: a lost race (409) re-reads and rebuilds on what the other writer
/// left, rather than failing the pass or overwriting it.
#[tokio::test]
async fn a_lost_write_race_rereads_and_rebuilds() {
    let patches_seen = Arc::new(Mutex::new(0usize));
    let counter = patches_seen.clone();
    let (out, calls) = record_queued(move |req| {
        let raced = *counter.lock().expect("count") > 0;
        match req.method.as_str() {
            // After the lost race the live object carries the mover's
            // `Verified` at a newer resourceVersion.
            "GET" if raced => {
                let mut live = live_policy("43");
                live["status"]["conditions"] = serde_json::to_value(io::upsert_condition(
                    &ready(),
                    "Verified",
                    true,
                    "VerificationSucceeded",
                    "quick verification succeeded",
                    Some(1),
                ))
                .expect("conditions");
                (StatusCode::OK, live)
            }
            "GET" => (StatusCode::OK, live_policy("41")),
            "PATCH" if req.path.ends_with("/status") => {
                let mut n = counter.lock().expect("count");
                *n += 1;
                match *n {
                    1 => (StatusCode::CONFLICT, status_body(409, "Conflict")),
                    _ => (StatusCode::OK, live_policy("44")),
                }
            }
            _ => (StatusCode::OK, req.body.clone()),
        }
    })
    .await;
    out.expect("record");
    let patches = status_patches(&calls);
    assert_eq!(patches.len(), 2, "{calls:?}");
    assert_eq!(patches[1]["metadata"]["resourceVersion"], "43");
    let conds = patches[1]["status"]["conditions"]
        .as_array()
        .expect("array");
    assert!(
        conds.iter().any(|c| c["type"] == "Verified"),
        "the mover's condition survives: {conds:?}"
    );
}

/// Re-review: a verify cell failed AND the queue bookkeeping failed. The
/// cell's error is the one returned (it is what the user must act on); the
/// bookkeeping error is logged, and the bookkeeping was still attempted first.
#[tokio::test]
async fn a_cell_error_is_returned_even_when_recording_the_queue_fails_too() {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let client = kopiur_testkit::routed_client("ns", move |req| {
        log.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone(), req.body.clone()));
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            status_body(500, "InternalError"),
        )
    });
    let ctx = crate::context::Context::test_context(client.clone());
    let policy = policy_with(ready());
    let pass = crate::snapshot_policy::reconcile::PolicyPass::new(
        &ctx,
        &policy,
        kube::Api::namespaced(client, "ns"),
        "ns".into(),
        "pg".into(),
    );
    let cell_error = crate::error::Error::MissingDependency("the cell's own failure".into());
    let err =
        super::super::verify_queue::record_queue_then_fail(&pass, &queued(), Some(cell_error))
            .await
            .expect_err("the pass fails");
    assert!(
        matches!(&err, crate::error::Error::MissingDependency(m) if m.contains("cell's own")),
        "the cell's error wins over the bookkeeping's 500: {err:?}"
    );
    assert!(
        seen.lock().expect("log").iter().any(|(m, _, _)| m == "GET"),
        "the queue state was still attempted before failing"
    );

    // With no cell error, the bookkeeping's own error is what fails the pass.
    let err = super::super::verify_queue::record_queue_then_fail(&pass, &queued(), None)
        .await
        .expect_err("recording failed");
    assert_eq!(err.api_code(), Some(500), "{err:?}");
}
