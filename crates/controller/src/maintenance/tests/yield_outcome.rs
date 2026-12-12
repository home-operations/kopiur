use super::*;

// --- #871: a run that YIELDED the lease is not an outcome ------------------

use crate::consts::RUN_OUTCOME_RECORDED_ANNOTATION;
use kopiur_api::common::RunVerdict;
use kopiur_api::consts::{LAST_RUN_SUCCEEDED_CONDITION, RUN_SUCCEEDED_REASON};
use kopiur_api::maintenance::{LEASE_HELD_BY_OTHER_REASON, LEASE_OWNED_CONDITION};

const EARLIER: &str = "2026-12-10T03:00:00Z";

/// A Maintenance whose quick mode has a 2-long failure streak, last handled
/// at [`EARLIER`], with the mover's `LeaseOwned` condition at `lease_status`.
fn failing_maint(lease_status: &str, lease_reason: &str) -> Maintenance {
    let quick = RunStatus {
        last_outcome: Some(RunVerdict::Failed),
        consecutive_failures: Some(2),
        last_handled_at: Some(EARLIER.into()),
        ..Default::default()
    };
    let mut m = maint_with(
        "0 * * * *",
        "0 3 * * *",
        Some(MaintenanceStatus {
            quick: Some(quick),
            ..Default::default()
        }),
    );
    m.metadata.namespace = Some("apps".into());
    m.status.as_mut().unwrap().conditions = crate::io::upsert_condition_status(
        &[],
        LEASE_OWNED_CONDITION,
        lease_status,
        lease_reason,
        "kopia maintenance owner is someone@else",
        Some(0),
    );
    m
}

fn apis(m: &Maintenance, log: &PatchLog) -> (Api<Maintenance>, Api<Job>) {
    let client = recording_client(log.clone(), serde_json::to_value(m).expect("json"), false);
    (
        Api::namespaced(client.clone(), "apps"),
        Api::namespaced(client, "apps"),
    )
}

#[tokio::test]
async fn a_yielded_slot_is_handled_but_folds_no_outcome() {
    let m = failing_maint("False", LEASE_HELD_BY_OTHER_REASON);
    let log = PatchLog::default();
    let (api, _) = apis(&m, &log);
    let now = Utc::now();
    record_handled_slot(&api, "nas-primary", &m, MaintenanceMode::Quick, now, now)
        .await
        .expect("record");
    let log = log.lock().expect("log").clone();
    assert_eq!(log.len(), 1, "{log:?}");
    let quick = &log[0].1["status"]["quick"];
    assert!(
        quick["lastHandledAt"].is_string(),
        "re-fire guard still written: {quick}"
    );
    assert!(
        quick["lastOutcome"].is_null(),
        "lastOutcome untouched: {quick}"
    );
    assert!(
        quick["consecutiveFailures"].is_null(),
        "streak untouched: {quick}"
    );
}

#[tokio::test]
async fn a_real_success_after_the_yield_resumes_folding() {
    // The mover's next REAL run flips LeaseOwned back to True.
    let m = failing_maint("True", "LeaseClaimed");
    let log = PatchLog::default();
    let (api, job_api) = apis(&m, &log);
    let mut job = Job::default();
    job.metadata.name = Some("nas-primary-q-1".into());
    let folded = fold_job_outcome(
        &api,
        &job_api,
        "nas-primary",
        &m,
        MaintenanceMode::Quick,
        &job,
        RunVerdict::Succeeded,
    )
    .await
    .expect("fold")
    .expect("a real success is folded");
    assert_eq!(folded.consecutive_failures, Some(0));
    let log = log.lock().expect("log").clone();
    let quick = &log[0].1["status"]["quick"];
    assert_eq!(quick["lastOutcome"], "Succeeded");
    assert_eq!(quick["consecutiveFailures"], 0);
    assert_eq!(
        log[1].1["metadata"]["annotations"][RUN_OUTCOME_RECORDED_ANNOTATION],
        "Succeeded"
    );

    // And LastRunSucceeded reads True again once that is the status.
    let mut healed = m.clone();
    healed.status.as_mut().unwrap().quick = Some(folded);
    let conds = maintenance_ready_conditions(&healed).expect("write");
    let last = conds
        .iter()
        .find(|c| c.type_ == LAST_RUN_SUCCEEDED_CONDITION)
        .expect("LastRunSucceeded");
    assert_eq!(
        (last.status.as_str(), last.reason.as_str()),
        ("True", RUN_SUCCEEDED_REASON)
    );
}

#[test]
fn last_run_succeeded_is_unknown_while_yielding() {
    for reason in [
        LEASE_HELD_BY_OTHER_REASON,
        kopiur_api::maintenance::LEASE_TAKEOVER_PROMPT_REASON,
    ] {
        let m = failing_maint("False", reason);
        let conds = maintenance_ready_conditions(&m).expect("write");
        let last = conds
            .iter()
            .find(|c| c.type_ == LAST_RUN_SUCCEEDED_CONDITION)
            .expect("LastRunSucceeded");
        assert_eq!(last.status, "Unknown", "{reason}");
        assert_eq!(last.reason, MAINTENANCE_YIELDING_REASON, "{reason}");
        assert!(
            last.message.contains("takeoverPolicy=Force"),
            "{}",
            last.message
        );
    }
}

#[tokio::test]
async fn a_yielded_manual_run_is_stamped_but_not_folded() {
    let m = failing_maint("False", LEASE_HELD_BY_OTHER_REASON);
    let log = PatchLog::default();
    let (api, job_api) = apis(&m, &log);
    let mut job = Job::default();
    job.metadata.name = Some("nas-primary-mq-1".into());
    let folded = fold_job_outcome(
        &api,
        &job_api,
        "nas-primary",
        &m,
        MaintenanceMode::Quick,
        &job,
        RunVerdict::Succeeded,
    )
    .await
    .expect("fold");
    assert_eq!(folded, None);
    let log = log.lock().expect("log").clone();
    assert_eq!(log.len(), 1, "only the Job stamp: {log:?}");
    assert_eq!(
        log[0].1["metadata"]["annotations"][RUN_OUTCOME_RECORDED_ANNOTATION],
        YIELDED_STAMP
    );
}
