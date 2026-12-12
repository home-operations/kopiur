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
    reconcile_rows_with_policy(schedule, rows, policy_body("apps", "pg")).await
}

/// [`reconcile_rows`] with the target policy answering `policy`.
async fn reconcile_rows_with_policy(
    schedule: SnapshotSchedule,
    rows: Vec<Snapshot>,
    policy: serde_json::Value,
) -> Vec<(String, serde_json::Value)> {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = body_recording_client(log.clone(), move |method, path| {
        if path.contains("/snapshotpolicies/") {
            return (StatusCode::OK, policy.clone());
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

/// #871 prune guard, policy half: the schedule recorded every Failed slot, but
/// the policy's cell has not — the over-the-bound child is kept. Once the
/// policy's recorded cell covers it, it is pruned. The oldest child is the
/// ONLY failure of its cell (PVC `a`; the ten newer ones are PVC `b`), so the
/// per-cell defence cap cannot release it and the policy fold alone decides.
#[tokio::test]
async fn a_failed_child_is_pruned_only_once_its_policy_recorded_it() {
    let slots: Vec<DateTime<Utc>> = (0..11).map(|d| at(2026, 1, 1 + d, 3, 0)).collect();
    let rows: Vec<Snapshot> = slots
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            let mut s = finished(*slot, SnapshotPhase::Failed);
            s.spec.source = Some(kopiur_api::snapshot::SnapshotSourceRef {
                source_index: 0,
                target: kopiur_api::snapshot::SnapshotSourceTarget::Pvc(
                    kopiur_api::snapshot::PvcTargetRef {
                        namespace: "apps".into(),
                        name: if i == 0 { "a" } else { "b" }.into(),
                    },
                ),
                group: None,
            });
            s.spec.policy_ref = Some(kopiur_api::common::PolicyRef {
                name: "pg".into(),
                namespace: None,
            });
            s.status.as_mut().unwrap().timing = Some(kopiur_api::snapshot::SnapshotTiming {
                start_time: None,
                end_time: Some(slot.to_rfc3339()),
                duration_seconds: None,
            });
            s
        })
        .collect();
    let oldest = rows[0].metadata.name.clone().unwrap();
    let mut schedule = failing_schedule(false);
    let last = slots[10].to_rfc3339();
    schedule.status.as_mut().unwrap().last_completed_run =
        Some(kopiur_api::snapshot_schedule::ScheduleRunOutcome {
            at: last.clone(),
            completed_at: Utc::now().to_rfc3339(),
            verdict: kopiur_api::common::RunVerdict::Failed,
            succeeded: 0,
            failed: 1,
            failed_snapshots: vec![],
        });
    let deletes = |reqs: &[(String, serde_json::Value)]| {
        reqs.iter()
            .filter(|(l, _)| l.starts_with("DELETE ") && l.contains("/snapshots/"))
            .map(|(l, _)| l.clone())
            .collect::<Vec<_>>()
    };
    let mut policy = policy_body("apps", "pg");
    policy["spec"]["sources"] = serde_json::json!([{
        "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
    }]);
    // The policy has recorded nothing: fail closed, nothing is deleted.
    let reqs = reconcile_rows_with_policy(schedule.clone(), rows.clone(), policy.clone()).await;
    assert!(deletes(&reqs).is_empty(), "{:?}", deletes(&reqs));
    // The policy's cell `a` covers the oldest child: it goes.
    let key_a = format!("#{}", crate::verification::member_tag("/pvc/a"));
    policy["status"] = serde_json::json!({ "runOutcome": { "cells": [{
        "key": key_a, "lastTerminalAt": Utc::now().to_rfc3339(), "verdict": "Failed",
        "consecutiveFailures": 11, "snapshot": "x",
    }]}});
    let reqs = reconcile_rows_with_policy(schedule, rows, policy).await;
    let gone = deletes(&reqs);
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert!(gone[0].contains(&oldest), "{gone:?}");
}

/// #871 round 2: `failedJobsHistoryLimit: 0` ("keep none") must not turn the
/// per-cell defence cap into "release everything". A cell's NEWEST failure is
/// never released by the cap, so with the policy's cell unrecorded the child
/// is kept; once the cell records it, "0 keeps none" applies and it goes.
#[tokio::test]
async fn limit_zero_never_prunes_a_failure_its_policy_has_not_recorded() {
    let slot = at(2026, 1, 1, 3, 0);
    let mut child = finished(slot, SnapshotPhase::Failed);
    child.spec.policy_ref = Some(kopiur_api::common::PolicyRef {
        name: "pg".into(),
        namespace: None,
    });
    child.status.as_mut().unwrap().timing = Some(kopiur_api::snapshot::SnapshotTiming {
        start_time: None,
        end_time: Some(slot.to_rfc3339()),
        duration_seconds: None,
    });
    let name = child.metadata.name.clone().unwrap();
    let mut schedule = failing_schedule(false);
    schedule.spec.failed_jobs_history_limit = Some(0);
    schedule.status.as_mut().unwrap().last_completed_run =
        Some(kopiur_api::snapshot_schedule::ScheduleRunOutcome {
            at: slot.to_rfc3339(),
            completed_at: Utc::now().to_rfc3339(),
            verdict: kopiur_api::common::RunVerdict::Failed,
            succeeded: 0,
            failed: 1,
            failed_snapshots: vec![],
        });
    let deletes = |reqs: &[(String, serde_json::Value)]| {
        reqs.iter()
            .filter(|(l, _)| l.starts_with("DELETE ") && l.contains("/snapshots/"))
            .map(|(l, _)| l.clone())
            .collect::<Vec<_>>()
    };
    // The schedule recorded the slot; the policy's cell has not: kept.
    let mut policy = policy_body("apps", "pg");
    let reqs =
        reconcile_rows_with_policy(schedule.clone(), vec![child.clone()], policy.clone()).await;
    assert!(deletes(&reqs).is_empty(), "{:?}", deletes(&reqs));
    // The policy's cell recorded it: "0 keeps none" prunes it.
    policy["status"] = serde_json::json!({ "runOutcome": { "cells": [{
        "key": "", "lastTerminalAt": Utc::now().to_rfc3339(), "verdict": "Failed",
        "consecutiveFailures": 1, "snapshot": "x",
    }]}});
    let reqs = reconcile_rows_with_policy(schedule, vec![child], policy).await;
    let gone = deletes(&reqs);
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert!(gone[0].contains(&name), "{gone:?}");
}
