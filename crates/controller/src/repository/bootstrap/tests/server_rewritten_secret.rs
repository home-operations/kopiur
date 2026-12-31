//! A login Secret that something rewrites all the time, with the same password in it:
//! External Secrets, a sealed-secrets resync, an annotation. Only its `resourceVersion`
//! can be compared, so each rewrite looks like a new password.

use serde_json::{Value, json};

use super::server::server_spec;
use super::server_lifecycle::{
    Cluster, both, condition, failed, launched, pass, ready, status, succeeded,
};
use crate::repository::tests::fixtures;

const URL: &str = "https://kopia:51515";

fn seconds_ago(seconds: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::seconds(seconds)).to_rfc3339()
}

fn now_at(secret: &'static str) -> Cluster {
    Cluster {
        secret,
        ..Cluster::default()
    }
}

/// `now_at(secret)`, with a finished Job that logged in with revision `used`.
fn finished(secret: &'static str, used: &'static str, result: Value) -> Cluster {
    Cluster {
        finished: Some((used, result)),
        ..now_at(secret)
    }
}

fn health(more: Value) -> Value {
    let mut health = json!({ "lastProbeAt": seconds_ago(1) });
    let more = more.as_object().unwrap().clone();
    health.as_object_mut().unwrap().extend(more);
    health
}

fn deletes_the_job(writes: &[(String, Value)]) -> bool {
    let mut lines = writes.iter().map(|(line, _)| line);
    lines.any(|l| l.starts_with("DELETE") && l.contains("/jobs/"))
}

/// The check runs beside the backups, whether or not health probes are on.
#[tokio::test]
async fn a_ready_repository_stays_ready_while_it_checks() {
    for probes in [true, false] {
        let mut spec = server_spec();
        spec["health"] = json!({ "probe": { "enabled": probes } });
        let repo = fixtures::namespaced(spec.clone(), ready(json!({})));
        let writes = pass(&repo, now_at("2")).await;
        assert!(launched(&writes).is_some(), "{probes}: {writes:?}");
        let begun = status(&writes);
        assert_eq!(begun.get("phase"), None, "{probes}");
        for stamp in ["probeAttemptAt", "lastEarlyConnectAt"] {
            assert!(begun["health"][stamp].is_string(), "{probes} {stamp}");
        }

        // What it found out is read, also when the Secret has changed again since.
        let checking = ready(json!({ "health": health(json!({
            "probeAttemptAt": seconds_ago(20), "lastEarlyConnectAt": seconds_ago(20) })) }));
        for live in ["2", "3"] {
            let repo = fixtures::namespaced(spec.clone(), checking.clone());
            let writes = pass(&repo, finished(live, "2", succeeded())).await;
            let done = status(&writes);
            assert_eq!(done["phase"], "Ready", "{probes} {live}");
            assert_eq!(done["resolvedCredentialVersion"], "2", "{probes} {live}");

            let writes = pass(&repo, finished(live, "2", failed("ServerAccessDenied"))).await;
            let done = status(&writes);
            assert_eq!(done["phase"], "Degraded", "{probes} {live}");
            assert_eq!(condition(&done, "Ready").1, "ServerAccessDenied");
        }
    }
}

/// One connect out of turn in two minutes, whatever the phase. The first one is at once.
#[tokio::test]
async fn rewrites_are_followed_at_most_every_two_minutes() {
    for phase in ["Ready", "Degraded"] {
        for (last_early, starts) in [(None, true), (Some(119), false), (Some(121), true)] {
            let state = ready(json!({ "phase": phase, "health": health(json!({
                "consecutiveProbeFailures": 9,
                "lastEarlyConnectAt": last_early.map(seconds_ago),
                "lastFailedConnect": { "url": URL, "credentialVersion": "2" } })) }));
            both(state, now_at("3"), |kind, writes| {
                let what = format!("{kind} {phase} {last_early:?}: {writes:?}");
                assert_eq!(launched(&writes).is_some(), starts, "{what}");
            })
            .await;
        }
    }
    // A retry whose turn it was does not count against a correction right after it.
    let due = ready(json!({ "phase": "Degraded", "health": {
        "lastProbeAt": "2026-01-01T00:00:00Z", "consecutiveProbeFailures": 9,
        "lastFailedConnect": { "url": URL, "credentialVersion": "2" } } }));
    both(due, now_at("2"), |kind, writes| {
        assert!(launched(&writes).is_some(), "{kind}");
        let health = &status(&writes)["health"];
        assert_eq!(health.get("lastEarlyConnectAt"), None, "{kind}");
    })
    .await;
}

/// The Secret changes faster than a Job runs. Each Job still gets its say, and only then
/// may another one take its place.
#[tokio::test]
async fn no_result_is_thrown_away_unread() {
    for (result, phase) in [
        (succeeded(), "Ready"),
        (failed("ServerAccessDenied"), "Failed"),
    ] {
        for (last_early, replaced) in [(20, false), (121, true)] {
            let first = json!({ "phase": "Initializing",
                "health": { "lastEarlyConnectAt": seconds_ago(last_early) } });
            let cluster = finished("3", "2", result.clone());
            both(first, cluster, |kind, writes| {
                let what = format!("{kind} {phase} {last_early}: {writes:?}");
                assert_eq!(status(&writes)["phase"], phase, "{what}");
                assert_eq!(deletes_the_job(&writes), replaced, "{what}");
                let position = |method: &str, part: &str| {
                    writes
                        .iter()
                        .position(|(l, _)| l.starts_with(method) && l.contains(part))
                };
                if replaced {
                    let (read, gone) = (position("PATCH", "/status"), position("DELETE", "/jobs/"));
                    assert!(read < gone, "{what}");
                }
            })
            .await;
        }
    }
    // A Job without its result yet is not read, so it is not replaced either.
    let mut pending = finished("3", "2", Value::Null);
    pending.finished = Some(("2", Value::Null));
    both(
        json!({ "phase": "Initializing" }),
        pending,
        |kind, writes| {
            assert!(!deletes_the_job(&writes), "{kind}: {writes:?}");
        },
    )
    .await;
}

/// Asking for a retry by hand still works while the recorded password is an older one.
#[tokio::test]
async fn a_retry_by_hand_replaces_a_job_that_was_read() {
    let refused = ready(
        json!({ "phase": "Failed", "conditions": [{ "type": "Stalled",
        "status": "True", "reason": "ServerAccessDenied", "message": "",
        "lastTransitionTime": "2026-01-01T00:00:00Z" }] }),
    );
    let mut repo = fixtures::namespaced(server_spec(), refused);
    let key = crate::consts::REVERIFY_REQUESTED_ANNOTATION;
    repo.metadata.annotations = Some([(key.into(), chrono::Utc::now().to_rfc3339())].into());
    let writes = pass(&repo, finished("2", "2", failed("ServerAccessDenied"))).await;
    assert!(deletes_the_job(&writes), "{writes:?}");
}
