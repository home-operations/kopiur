//! #871: the IO half of the trigger pass (`run_trigger_pass`) against a
//! hermetic mock apiserver — what it applies (and that it never sets an
//! ownerRef), and that its two Events are transition-gated.

use std::sync::{Arc, Mutex};

use super::trigger::{TOKEN, child, manual, recorded_with, trig_policy};
use super::*;
use crate::context::Context;
use crate::snapshot_policy::reconcile::PolicyPass;
use crate::snapshot_policy::trigger::trigger_cells;
use crate::snapshot_policy::trigger_mint::run_trigger_pass;
use kopiur_api::common::RepositoryKind;
use kopiur_api::snapshot_policy::TriggerPhase;

/// One request the mock saw: method, path, JSON body.
type Seen = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

/// A mock apiserver that records every request and echoes its body back.
fn echo_client(seen: Seen) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let seen = seen.clone();
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            seen.lock().expect("log").push((method, path, body.clone()));
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string().into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "ns")
}

/// A two-repository (so two-cell) policy with `status.trigger` = `status`.
fn two_repo_policy(status: serde_json::Value) -> SnapshotPolicy {
    let mut p = trig_policy(false, manual(TOKEN), status);
    p.spec.repository = None;
    p.spec.repositories = ["nas", "b2"]
        .into_iter()
        .map(|n| kopiur_api::common::RepositoryRef {
            kind: RepositoryKind::Repository,
            name: n.into(),
            namespace: None,
        })
        .collect();
    p
}

async fn pass_once(
    policy: &SnapshotPolicy,
    children: &[Snapshot],
) -> (
    Option<kopiur_api::snapshot_policy::TriggerStatus>,
    Vec<(String, String, serde_json::Value)>,
) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let client = echo_client(seen.clone());
    let ctx = Context::test_context(client.clone());
    let pass = PolicyPass::new(
        &ctx,
        policy,
        kube::Api::namespaced(client, "ns"),
        "ns".into(),
        "pg".into(),
    );
    let status = run_trigger_pass(&pass, true, children).await.expect("pass");
    let log = seen.lock().unwrap().clone();
    (status, log)
}

fn events(log: &[(String, String, serde_json::Value)]) -> Vec<&serde_json::Value> {
    log.iter()
        .filter(|(m, p, _)| m == "POST" && p.ends_with("/events"))
        .map(|(_, _, b)| b)
        .collect()
}

#[tokio::test]
async fn mint_applies_every_cell_without_owner_and_announces_once() {
    let fresh = two_repo_policy(serde_json::Value::Null);
    let (status, log) = pass_once(&fresh, &[]).await;
    let status = status.expect("a status to write");
    assert_eq!(status.phase, Some(TriggerPhase::Running));
    let applies: Vec<&serde_json::Value> = log
        .iter()
        .filter(|(m, p, _)| m == "PATCH" && p.contains("/snapshots/"))
        .map(|(_, _, b)| b)
        .collect();
    assert_eq!(applies.len(), 2, "{log:?}");
    for body in &applies {
        assert!(
            body["metadata"].get("ownerReferences").is_none(),
            "a trigger child must carry no ownerRef: {body}"
        );
        assert_eq!(
            body["metadata"]["labels"]["kopiur.home-operations.com/origin"],
            "manual"
        );
    }
    let ev = events(&log);
    assert_eq!(ev.len(), 1, "{log:?}");
    assert_eq!(ev[0]["reason"], "TriggeredRunStarted");
    assert_eq!(ev[0]["type"], "Normal");

    // Next pass: both children observed running — nothing applied, no event.
    let cells = trigger_cells(&fresh, TOKEN, None);
    let names: Vec<&str> = status.snapshots.iter().map(String::as_str).collect();
    let tracked = two_repo_policy(recorded_with(TOKEN, "Running", &names, &[]));
    let running: Vec<Snapshot> = cells
        .iter()
        .map(|c| child(&tracked, TOKEN, c, Some(SnapshotPhase::Running)))
        .collect();
    let (status, log) = pass_once(&tracked, &running).await;
    assert_eq!(status.unwrap().phase, Some(TriggerPhase::Running));
    assert!(log.is_empty(), "steady pass makes no request: {log:?}");
}

#[tokio::test]
async fn warning_fires_only_on_the_transition_to_failed() {
    let fresh = two_repo_policy(serde_json::Value::Null);
    let cells = trigger_cells(&fresh, TOKEN, None);
    let names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    let running = two_repo_policy(recorded_with(
        TOKEN,
        "Running",
        &names,
        &[(names[0], "Running"), (names[1], "Running")],
    ));
    let finished = vec![
        child(&running, TOKEN, &cells[0], Some(SnapshotPhase::Succeeded)),
        child(&running, TOKEN, &cells[1], Some(SnapshotPhase::Failed)),
    ];
    let (status, log) = pass_once(&running, &finished).await;
    assert_eq!(status.unwrap().phase, Some(TriggerPhase::Failed));
    let ev = events(&log);
    assert_eq!(ev.len(), 1, "{log:?}");
    assert_eq!(ev[0]["reason"], "TriggeredRunFailed");
    assert_eq!(ev[0]["type"], "Warning");
    assert!(
        ev[0]["note"]
            .as_str()
            .unwrap_or_default()
            .contains(&cells[1].name),
        "{}",
        ev[0]
    );

    // Pinned afterwards: no status write, no second Warning.
    let failed = two_repo_policy(recorded_with(TOKEN, "Failed", &names, &[]));
    let (status, log) = pass_once(&failed, &finished).await;
    assert_eq!(status, None);
    assert!(events(&log).is_empty(), "{log:?}");
}
