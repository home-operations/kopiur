//! #892: the `VerificationQueued` condition — set on entering the verify
//! queue, healed once nothing waits, and written on transitions only.

use super::*;

use super::super::verify_queue::{
    VERIFY_SLOT_ACQUIRED_MESSAGE, verification_queued_conditions, verification_queued_message,
};
use crate::consts::{
    VERIFICATION_QUEUED_CONDITION, VERIFY_SLOT_ACQUIRED_REASON, WAITING_FOR_VERIFY_SLOT_REASON,
};
use crate::verification::VerifyCellOutcome;

fn on() -> VerifyQueuedOn {
    VerifyQueuedOn {
        repo_kind: "ClusterRepository",
        repo: "nas".into(),
        live: 4,
        cap: std::num::NonZeroUsize::new(4).unwrap(),
    }
}

fn queued_cond(
    conds: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<(String, String)> {
    conds
        .iter()
        .find(|c| c.type_ == VERIFICATION_QUEUED_CONDITION)
        .map(|c| (c.status.clone(), c.reason.clone()))
}

fn ready() -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    io::upsert_condition(&[], "Ready", true, "Reconciled", "ok", Some(1))
}

/// A policy that has never queued never grows the condition.
#[test]
fn a_policy_that_never_queues_never_grows_the_condition() {
    assert_eq!(
        verification_queued_conditions(&ready(), None, Some(1)),
        None
    );
}

/// Entering the queue writes `True`/`WaitingForVerifySlot`, preserving the
/// other conditions; staying queued writes nothing.
#[test]
fn entering_the_queue_sets_true_once() {
    let set = verification_queued_conditions(&ready(), Some(&on()), Some(1))
        .expect("entering the queue is a transition");
    assert_eq!(
        queued_cond(&set),
        Some(("True".into(), WAITING_FOR_VERIFY_SLOT_REASON.into()))
    );
    assert!(
        set.iter().any(|c| c.type_ == "Ready"),
        "Ready preserved: {set:?}"
    );
    assert_eq!(
        verification_queued_conditions(&set, Some(&on()), Some(1)),
        None,
        "a steady queue rewrites nothing"
    );
}

/// Once nothing waits, the condition heals to `False`/`VerifySlotAcquired`;
/// a healed policy then writes nothing until it queues again.
#[test]
fn leaving_the_queue_heals_to_false() {
    let set = verification_queued_conditions(&ready(), Some(&on()), Some(1)).unwrap();
    let healed = verification_queued_conditions(&set, None, Some(1)).expect("heal");
    assert_eq!(
        queued_cond(&healed),
        Some(("False".into(), VERIFY_SLOT_ACQUIRED_REASON.into()))
    );
    let msg = &healed
        .iter()
        .find(|c| c.type_ == VERIFICATION_QUEUED_CONDITION)
        .unwrap()
        .message;
    assert_eq!(msg, VERIFY_SLOT_ACQUIRED_MESSAGE);
    assert_eq!(verification_queued_conditions(&healed, None, Some(1)), None);
    // Queueing again flips it back.
    let again = verification_queued_conditions(&healed, Some(&on()), Some(1)).unwrap();
    assert_eq!(queued_cond(&again).unwrap().0, "True");
}

/// The message names the repository, the counts and the knob, and says no
/// action is needed.
#[test]
fn the_queued_message_says_what_why_and_fix() {
    let msg = verification_queued_message(&on());
    for needle in [
        "ClusterRepository nas",
        "4/4 verify Jobs",
        "maxConcurrentVerifyJobs",
        "starts on its own",
        "oldest due first",
        "0 for no limit",
    ] {
        assert!(msg.contains(needle), "{needle:?} missing: {msg}");
    }
}

/// The roll-up keeps the FIRST queued cell and ignores every other outcome.
#[test]
fn the_queue_roll_up_keeps_the_first_queued_cell() {
    let cap = std::num::NonZeroUsize::new(2).unwrap();
    let nas = RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("backups".into()),
    };
    let offsite = RepositoryRef {
        name: "offsite".into(),
        ..nas.clone()
    };
    let mut queued = None;
    for outcome in [
        VerifyCellOutcome::Unconfigured,
        VerifyCellOutcome::NotDue,
        VerifyCellOutcome::Held,
        VerifyCellOutcome::Running,
        VerifyCellOutcome::Finished,
        VerifyCellOutcome::Spawned,
    ] {
        note_queued(&mut queued, outcome, &nas);
    }
    assert_eq!(queued, None);
    note_queued(
        &mut queued,
        VerifyCellOutcome::Queued { live: 2, cap },
        &nas,
    );
    note_queued(
        &mut queued,
        VerifyCellOutcome::Queued { live: 9, cap },
        &offsite,
    );
    let got = queued.expect("queued");
    assert_eq!(got.repo, "backups/nas");
    assert_eq!(got.repo_kind, "Repository");
    assert_eq!(got.live, 2);
}

// --- the IO half: one transition-gated write on the LIVE array ------------

type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, String, serde_json::Value)>>>;

/// Records every request. A GET or PATCH of the policy answers with `live`
/// (the object as the apiserver holds it); anything else echoes its body.
fn echo_client(seen: Seen, live: serde_json::Value) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let seen = seen.clone();
        let live = live.clone();
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            let reply = match path.contains("/snapshotpolicies/pg") {
                true => live.clone(),
                false => body.clone(),
            };
            seen.lock().expect("log").push((method, path, body));
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(Body::from(reply.to_string().into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "ns")
}

fn policy_with(
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "ns", "generation": 1 },
        "spec": {
            "repository": { "name": "nas" },
            "sources": [{ "pvc": { "name": "data" } }],
        },
        "status": { "conditions": conditions },
    }))
    .expect("policy fixture")
}

async fn record(
    policy: &SnapshotPolicy,
    queued: Option<&VerifyQueuedOn>,
) -> Vec<(String, String, serde_json::Value)> {
    record_against(policy, policy, queued).await
}

/// `policy` is the pass's (reconcile-start) copy, `live` what a re-read sees.
async fn record_against(
    policy: &SnapshotPolicy,
    live: &SnapshotPolicy,
    queued: Option<&VerifyQueuedOn>,
) -> Vec<(String, String, serde_json::Value)> {
    let seen: Seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = echo_client(seen.clone(), serde_json::to_value(live).unwrap());
    let ctx = crate::context::Context::test_context(client.clone());
    let pass = crate::snapshot_policy::reconcile::PolicyPass::new(
        &ctx,
        policy,
        kube::Api::namespaced(client, "ns"),
        "ns".into(),
        "pg".into(),
    );
    super::super::verify_queue::record_verification_queued(&pass, queued)
        .await
        .expect("record");
    seen.lock().unwrap().clone()
}

#[tokio::test]
async fn entering_the_queue_patches_once_and_announces_once() {
    let log = record(&policy_with(ready()), Some(&on())).await;
    let patches: Vec<&serde_json::Value> = log
        .iter()
        .filter(|(m, p, _)| m == "PATCH" && p.ends_with("/snapshotpolicies/pg/status"))
        .map(|(_, _, b)| b)
        .collect();
    assert_eq!(patches.len(), 1, "{log:?}");
    let conds = patches[0]["status"]["conditions"]
        .as_array()
        .expect("array");
    assert!(conds.iter().any(|c| c["type"] == "Ready"), "{conds:?}");
    assert!(
        conds
            .iter()
            .any(|c| c["type"] == VERIFICATION_QUEUED_CONDITION
                && c["status"] == "True"
                && c["reason"] == WAITING_FOR_VERIFY_SLOT_REASON),
        "{conds:?}"
    );
    let events = log
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.ends_with("/events"))
        .count();
    assert_eq!(events, 1, "{log:?}");
}

#[tokio::test]
async fn a_steady_queue_or_a_never_queued_policy_makes_no_request() {
    let queued = verification_queued_conditions(&ready(), Some(&on()), Some(1)).unwrap();
    assert!(record(&policy_with(queued), Some(&on())).await.is_empty());
    assert!(record(&policy_with(ready()), None).await.is_empty());
}

#[tokio::test]
async fn healing_patches_without_an_event() {
    let queued = verification_queued_conditions(&ready(), Some(&on()), Some(1)).unwrap();
    let log = record(&policy_with(queued), None).await;
    assert_eq!(
        log.iter().filter(|(m, _, _)| m == "PATCH").count(),
        1,
        "{log:?}"
    );
    assert!(
        !log.iter()
            .any(|(m, p, _)| m == "POST" && p.ends_with("/events"))
    );
}

/// The write builds on the LIVE conditions: a `Verified` the verify mover
/// upserted after the pass started must survive it.
#[tokio::test]
async fn the_write_keeps_a_verified_the_mover_wrote_meanwhile() {
    let start = policy_with(ready());
    let verified = io::upsert_condition(
        &ready(),
        "Verified",
        true,
        "VerificationSucceeded",
        "quick verification succeeded",
        Some(0),
    );
    let live = policy_with(verified);
    let log = record_against(&start, &live, Some(&on())).await;
    let patch = log
        .iter()
        .find(|(m, p, _)| m == "PATCH" && p.ends_with("/status"))
        .map(|(_, _, b)| b)
        .expect("a patch");
    let conds = patch["status"]["conditions"].as_array().unwrap();
    assert!(conds.iter().any(|c| c["type"] == "Verified"), "{conds:?}");
}
