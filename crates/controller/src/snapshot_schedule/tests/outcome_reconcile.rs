//! #871 end to end through `reconcile_inner`: a fire stamps the slot
//! annotation on its children and records the folded outcome (never a
//! hard-coded streak); the not-due path writes a newly completed slot.

use super::*;
use kopiur_api::consts::{LAST_RUN_SUCCEEDED_CONDITION, SLOT_ANNOTATION};

/// Drive one reconcile with the Snapshot store primed with `rows`; returns
/// every request made (Snapshot applies answer with a real `Snapshot`).
async fn reconcile_rows(
    schedule: SnapshotSchedule,
    rows: Vec<Snapshot>,
) -> Vec<(String, serde_json::Value)> {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = body_recording_client(log.clone(), |method, path| {
        if path.contains("/snapshotpolicies/") {
            return (StatusCode::OK, policy_body("apps", "pg"));
        }
        if path.contains("/repositories/") {
            let repo = repository_body("apps", "repo", serde_json::json!({}));
            return (StatusCode::OK, repo);
        }
        if path.contains("/snapshotschedules/") {
            return (StatusCode::OK, schedule_body("apps", "nightly"));
        }
        if method != http::Method::DELETE && path.contains("/snapshots/") {
            return (StatusCode::OK, live_snapshot_body("apps", "run"));
        }
        (StatusCode::OK, ok_status())
    });
    let ctx = Context::test_context(client);
    prime_snapshot_store(&ctx, rows, true);
    reconcile_inner(&schedule, &ctx)
        .await
        .expect("reconcile must succeed");
    log.lock().unwrap().clone()
}

/// A finished child of `nightly` for `slot` (legacy name, no annotation).
fn finished(slot: DateTime<Utc>, phase: SnapshotPhase) -> Snapshot {
    let mut s = run_in_phase(&scheduled_backup_name("nightly", slot), Some(phase), false);
    s.metadata.namespace = Some("apps".into());
    s.metadata.labels = Some(BTreeMap::from([(
        crate::consts::SCHEDULE_LABEL.to_string(),
        "nightly".to_string(),
    )]));
    s
}

/// A pinned schedule whose status records a failed streak of 2.
fn failing_schedule(due: bool) -> SnapshotSchedule {
    let mut s = inheriting_pinned_schedule(None);
    let st = s.status.as_mut().unwrap();
    st.consecutive_failures = Some(2);
    if due {
        st.next_schedule.as_mut().unwrap().at =
            Some((Utc::now() - chrono::Duration::minutes(5)).to_rfc3339());
    }
    s
}

#[tokio::test]
async fn a_fire_stamps_the_slot_and_records_the_folded_streak() {
    let prior = finished(at(2026, 1, 1, 3, 0), SnapshotPhase::Failed);
    let requests = reconcile_rows(failing_schedule(true), vec![prior]).await;
    let mint = requests
        .iter()
        .find(|(l, _)| l.starts_with("PATCH ") && l.contains("/snapshots/"))
        .expect("the due slot fires");
    let stamped = mint.1["metadata"]["annotations"][SLOT_ANNOTATION]
        .as_str()
        .expect("slot annotation on the minted child");
    assert!(kopiur_api::common::parse_rfc3339_utc(stamped).is_some());
    let status = status_patch(&requests).expect("the fire writes status");
    assert_eq!(status["consecutiveFailures"], 3, "{status}");
    assert_eq!(status["lastCompletedRun"]["verdict"], "Failed");
}

#[tokio::test]
async fn the_wait_path_records_a_newly_completed_slot() {
    let done = finished(at(2026, 1, 1, 3, 0), SnapshotPhase::Succeeded);
    let requests = reconcile_rows(failing_schedule(false), vec![done]).await;
    let status = status_patch(&requests).expect("a completed slot forces a write");
    assert_eq!(status["consecutiveFailures"], 0, "{status}");
    assert_eq!(status["lastCompletedRun"]["verdict"], "Succeeded");
    let conds = status["conditions"].as_array().unwrap();
    assert!(
        conds
            .iter()
            .any(|c| c["type"] == LAST_RUN_SUCCEEDED_CONDITION && c["status"] == "True")
    );
}
