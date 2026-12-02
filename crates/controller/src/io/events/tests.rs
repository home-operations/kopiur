//! The one Event publish primitive (WI-11): every helper builds its Event via
//! [`build_event`] and sends it through [`publish_event`].

use super::*;

use std::sync::{Arc, Mutex};

use http::StatusCode;
use kopiur_testkit::{LogFormat, logging_client};
use kube::runtime::events::Reporter;

fn regarding() -> ObjectReference {
    ObjectReference {
        api_version: Some("kopiur.home-operations.com/v1alpha1".into()),
        kind: Some("Snapshot".into()),
        name: Some("nightly".into()),
        namespace: Some("apps".into()),
        uid: Some("uid-1".into()),
        ..Default::default()
    }
}

#[test]
fn build_event_carries_every_field_and_no_secondary() {
    let e = build_event(EventType::Warning, "Reason", "Action", "the note".into());
    assert_eq!(e.type_, EventType::Warning);
    assert_eq!(e.reason, "Reason");
    assert_eq!(e.action, "Action");
    assert_eq!(e.note.as_deref(), Some("the note"));
    assert!(e.secondary.is_none());

    let n = build_event(EventType::Normal, "R", "A", String::new());
    assert_eq!(n.type_, EventType::Normal);
    assert_eq!(
        n.note.as_deref(),
        Some(""),
        "the note is always Some, even empty"
    );
}

#[tokio::test]
async fn publish_event_posts_one_event_in_the_regarding_namespace() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(
        log.clone(),
        StatusCode::CREATED,
        serde_json::json!({}),
        "default",
        LogFormat::MethodPath,
    );
    let recorder = Recorder::new(client, Reporter::from("kopiur-test"));
    publish_event(
        &recorder,
        &regarding(),
        EventType::Normal,
        "SnapshotOrphaned",
        "Orphan",
        "note",
    )
    .await;
    let log = log.lock().unwrap();
    assert_eq!(
        log.as_slice(),
        ["POST /apis/events.k8s.io/v1/namespaces/apps/events"],
        "{log:?}"
    );
}

#[tokio::test]
async fn publish_event_failure_is_best_effort_never_a_panic() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(
        log.clone(),
        StatusCode::INTERNAL_SERVER_ERROR,
        serde_json::json!({"kind": "Status", "code": 500, "message": "boom"}),
        "default",
        LogFormat::MethodPath,
    );
    let recorder = Recorder::new(client, Reporter::from("kopiur-test"));
    // Must return normally: a dropped Event never fails a reconcile.
    publish_event(&recorder, &regarding(), EventType::Warning, "R", "A", "n").await;
    assert!(!log.lock().unwrap().is_empty(), "the publish was attempted");
}
