use super::*;

// --- #871: run outcomes, LastRunSucceeded, opt-in RunOutcome readiness ------

use crate::consts::{READY_CONDITION, STALLED_CONDITION};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{ReadinessMode, ReadinessSpec, RunVerdict};
use kopiur_api::consts::{
    LAST_RUN_FAILED_READY_REASON, LAST_RUN_SUCCEEDED_CONDITION, NO_COMPLETED_RUN_REASON,
    RUN_FAILED_REASON, RUN_SUCCEEDED_REASON,
};
use kopiur_api::{ManualRunMode, ManualRunPhase, ManualRunStatus};

fn outcome(verdict: RunVerdict, streak: i64) -> RunStatus {
    RunStatus {
        last_outcome: Some(verdict),
        consecutive_failures: Some(streak),
        ..Default::default()
    }
}

fn status(quick: Option<RunStatus>, full: Option<RunStatus>) -> MaintenanceStatus {
    MaintenanceStatus {
        quick,
        full,
        ..Default::default()
    }
}

fn cond<'a>(conds: &'a [Condition], type_: &str) -> &'a Condition {
    conds
        .iter()
        .find(|c| c.type_ == type_)
        .unwrap_or_else(|| panic!("no {type_} condition in {conds:?}"))
}

fn with_readiness(mut m: Maintenance, mode: ReadinessMode, threshold: u32) -> Maintenance {
    m.spec.readiness = Some(ReadinessSpec {
        mode,
        failure_threshold: threshold,
    });
    m
}

fn full_failed_maint() -> Maintenance {
    maint_with(
        "0 */6 * * *",
        "0 3 * * *",
        Some(status(
            Some(outcome(RunVerdict::Succeeded, 0)),
            Some(outcome(RunVerdict::Failed, 1)),
        )),
    )
}

#[test]
fn failed_job_increments_streak() {
    // First-ever failure starts the streak at 1.
    let first = record_run_outcome(None, RunVerdict::Failed);
    assert_eq!(first.consecutive_failures, Some(1));
    assert_eq!(first.last_outcome, Some(RunVerdict::Failed));

    // A further failure increments, and mover-owned fields are carried over.
    let prev = RunStatus {
        last_run_at: Some("2026-12-10T03:00:00Z".into()),
        last_content_reclaimed_bytes: Some(42),
        ..outcome(RunVerdict::Failed, 2)
    };
    let next = record_run_outcome(Some(&prev), RunVerdict::Failed);
    assert_eq!(next.consecutive_failures, Some(3));
    assert_eq!(next.last_outcome, Some(RunVerdict::Failed));
    assert_eq!(next.last_run_at, prev.last_run_at);
    assert_eq!(next.last_content_reclaimed_bytes, Some(42));
}

#[test]
fn success_resets_streak() {
    let prev = outcome(RunVerdict::Failed, 3);
    let next = record_run_outcome(Some(&prev), RunVerdict::Succeeded);
    assert_eq!(next.consecutive_failures, Some(0));
    assert_eq!(next.last_outcome, Some(RunVerdict::Succeeded));

    // And the health reduces back to a success.
    let h = maintenance_run_health(Some(&status(Some(next), None)));
    assert_eq!(h.verdict, Some(RunVerdict::Succeeded));
    assert_eq!(h.streak, 0);
}

#[test]
fn no_run_yet_is_no_verdict() {
    let h = maintenance_run_health(None);
    assert_eq!(h.verdict, None);
    let h = maintenance_run_health(Some(&status(None, None)));
    assert_eq!(h.verdict, None);
}

#[test]
fn full_failure_not_masked_by_quick_success() {
    let st = status(
        Some(outcome(RunVerdict::Succeeded, 0)),
        Some(outcome(RunVerdict::Failed, 2)),
    );
    let h = maintenance_run_health(Some(&st));
    assert_eq!(h.verdict, Some(RunVerdict::Failed));
    assert_eq!(h.streak, 2, "streak is the worst per-mode streak");
    assert!(h.detail.contains("full"), "{}", h.detail);
    assert!(!h.detail.contains("quick"), "{}", h.detail);
}

#[test]
fn failed_manual_healed_by_later_same_mode_success() {
    let manual = ManualRunStatus {
        requested_at: Some("2026-12-10T10:00:00Z".into()),
        mode: Some(ManualRunMode::Quick),
        phase: Some(ManualRunPhase::Failed),
        completed_at: Some("2026-12-10T10:05:00Z".into()),
    };
    let quick_success_at = |ts: &str| RunStatus {
        last_handled_at: Some(ts.into()),
        ..outcome(RunVerdict::Succeeded, 0)
    };

    // A quick success observed AFTER the failed manual quick run heals it.
    let mut st = status(Some(quick_success_at("2026-12-10T12:00:00Z")), None);
    st.manual_run = Some(manual.clone());
    let h = maintenance_run_health(Some(&st));
    assert_eq!(h.verdict, Some(RunVerdict::Succeeded), "{h:?}");

    // A quick success from BEFORE the manual failure does not.
    let mut st = status(Some(quick_success_at("2026-12-10T09:00:00Z")), None);
    st.manual_run = Some(manual.clone());
    let h = maintenance_run_health(Some(&st));
    assert_eq!(h.verdict, Some(RunVerdict::Failed), "{h:?}");
    assert!(h.streak >= 1);
    assert!(h.detail.contains("manual"), "{}", h.detail);

    // A quick success does not heal a failed manual FULL run (quick does less).
    let mut st = status(Some(quick_success_at("2026-12-10T12:00:00Z")), None);
    st.manual_run = Some(ManualRunStatus {
        mode: Some(ManualRunMode::Full),
        ..manual
    });
    let h = maintenance_run_health(Some(&st));
    assert_eq!(h.verdict, Some(RunVerdict::Failed), "{h:?}");
}

/// A full run does everything a quick run does, so a full success after a
/// failed manual QUICK run heals it — the same full-heals-quick rule
/// `healed_quick` applies to the per-mode outcome. The healed quick block
/// keeps its old timestamps (only its outcome is rewritten), so the full
/// block's own timestamp is what proves "later".
#[test]
fn failed_manual_quick_healed_by_later_full_success() {
    let manual = ManualRunStatus {
        requested_at: Some("2026-12-10T10:00:00Z".into()),
        mode: Some(ManualRunMode::Quick),
        phase: Some(ManualRunPhase::Failed),
        completed_at: Some("2026-12-10T10:05:00Z".into()),
    };
    let at = |ts: &str, verdict: RunVerdict| RunStatus {
        last_handled_at: Some(ts.into()),
        ..outcome(verdict, 0)
    };
    // The state `healed_quick` leaves: quick reads Succeeded but its
    // timestamps still predate the manual failure; full succeeded after it.
    let mut st = status(
        Some(at("2026-12-10T10:00:00Z", RunVerdict::Succeeded)),
        Some(at("2026-12-10T11:00:00Z", RunVerdict::Succeeded)),
    );
    st.manual_run = Some(manual.clone());
    let h = maintenance_run_health(Some(&st));
    assert_eq!(h.verdict, Some(RunVerdict::Succeeded), "{h:?}");
    assert_eq!(h.streak, 0);

    // A full success from BEFORE the manual quick failure does not heal it.
    let mut st = status(
        None,
        Some(at("2026-12-10T09:00:00Z", RunVerdict::Succeeded)),
    );
    st.manual_run = Some(manual.clone());
    let h = maintenance_run_health(Some(&st));
    assert_eq!(h.verdict, Some(RunVerdict::Failed), "{h:?}");

    // A later FAILED full run does not heal it either.
    let mut st = status(None, Some(at("2026-12-10T11:00:00Z", RunVerdict::Failed)));
    st.manual_run = Some(manual);
    let h = maintenance_run_health(Some(&st));
    assert_eq!(h.verdict, Some(RunVerdict::Failed), "{h:?}");
    assert!(h.detail.contains("manual quick"), "{}", h.detail);
}

#[test]
fn reconciled_mode_ready_unchanged_on_failure() {
    // Default readiness (absent) = Reconciled: a failure is reported by
    // LastRunSucceeded only; Ready stays True.
    let m = full_failed_maint();
    let conds = maintenance_ready_conditions(&m).expect("first write");
    assert_eq!(cond(&conds, READY_CONDITION).status, "True");
    let last = cond(&conds, LAST_RUN_SUCCEEDED_CONDITION);
    assert_eq!(last.status, "False");
    assert_eq!(last.reason, RUN_FAILED_REASON);

    // Transition-guarded (G6): re-folding the written conditions is a no-op.
    let mut again = m.clone();
    again.status.as_mut().unwrap().conditions = conds;
    again.metadata.generation = m.metadata.generation;
    assert_eq!(maintenance_ready_conditions(&again), None);
}

#[test]
fn last_run_succeeded_written_with_both_polarities_and_unknown() {
    let none = maint_with("0 */6 * * *", "0 3 * * *", None);
    let conds = maintenance_ready_conditions(&none).expect("write");
    let last = cond(&conds, LAST_RUN_SUCCEEDED_CONDITION);
    assert_eq!(
        (last.status.as_str(), last.reason.as_str()),
        ("Unknown", NO_COMPLETED_RUN_REASON)
    );

    let ok = maint_with(
        "0 */6 * * *",
        "0 3 * * *",
        Some(status(Some(outcome(RunVerdict::Succeeded, 0)), None)),
    );
    let conds = maintenance_ready_conditions(&ok).expect("write");
    let last = cond(&conds, LAST_RUN_SUCCEEDED_CONDITION);
    assert_eq!(
        (last.status.as_str(), last.reason.as_str()),
        ("True", RUN_SUCCEEDED_REASON)
    );
}

#[test]
fn run_outcome_mode_stalls_on_failure() {
    let m = with_readiness(full_failed_maint(), ReadinessMode::RunOutcome, 1);
    let conds = maintenance_ready_conditions(&m).expect("write");
    let ready = cond(&conds, READY_CONDITION);
    assert_eq!(ready.status, "False");
    assert_eq!(ready.reason, LAST_RUN_FAILED_READY_REASON);
    assert_eq!(cond(&conds, STALLED_CONDITION).status, "True");
    assert_eq!(cond(&conds, LAST_RUN_SUCCEEDED_CONDITION).status, "False");

    // Below the threshold the failure is tolerated: Ready stays True, but
    // LastRunSucceeded still reports the raw latest outcome.
    let m = with_readiness(full_failed_maint(), ReadinessMode::RunOutcome, 2);
    let conds = maintenance_ready_conditions(&m).expect("write");
    assert_eq!(cond(&conds, READY_CONDITION).status, "True");
    assert_eq!(cond(&conds, LAST_RUN_SUCCEEDED_CONDITION).status, "False");
}

#[test]
fn lease_yield_still_takes_precedence() {
    use kopiur_api::maintenance::{LEASE_HELD_BY_OTHER_REASON, LEASE_OWNED_CONDITION};
    let mut m = with_readiness(full_failed_maint(), ReadinessMode::RunOutcome, 1);
    m.status.as_mut().unwrap().conditions = crate::io::upsert_condition_status(
        &[],
        LEASE_OWNED_CONDITION,
        "False",
        LEASE_HELD_BY_OTHER_REASON,
        "kopia maintenance owner is someone@else",
        Some(0),
    );
    let conds = maintenance_ready_conditions(&m).expect("write");
    let ready = cond(&conds, READY_CONDITION);
    assert_eq!(ready.status, "False");
    assert_eq!(ready.reason, "MaintenanceYielding");
    // LastRunSucceeded is still written — Unknown while yielding, not the
    // stale False — and the lease condition survives.
    let last = cond(&conds, LAST_RUN_SUCCEEDED_CONDITION);
    assert_eq!(
        (last.status.as_str(), last.reason.as_str()),
        ("Unknown", "MaintenanceYielding")
    );
    assert_eq!(
        cond(&conds, LEASE_OWNED_CONDITION).reason,
        LEASE_HELD_BY_OTHER_REASON
    );
}

#[test]
fn a_job_outcome_is_folded_exactly_once() {
    use crate::consts::RUN_OUTCOME_RECORDED_ANNOTATION;
    let mut job = Job::default();
    assert!(!run_outcome_recorded(&job));
    job.metadata.annotations = Some(
        [(
            RUN_OUTCOME_RECORDED_ANNOTATION.to_string(),
            "Failed".to_string(),
        )]
        .into_iter()
        .collect(),
    );
    assert!(run_outcome_recorded(&job));
}

#[test]
fn outcome_patch_touches_only_the_outcome_fields() {
    let rs = outcome(RunVerdict::Failed, 4);
    let body = run_outcome_patch(MaintenanceMode::Full, &rs);
    assert_eq!(
        body,
        serde_json::json!({ "full": { "lastOutcome": "Failed", "consecutiveFailures": 4 } })
    );
}

#[tokio::test]
async fn a_failed_job_is_folded_once_then_stamped() {
    use crate::consts::RUN_OUTCOME_RECORDED_ANNOTATION;
    let mut m = full_failed_maint();
    m.metadata.namespace = Some("apps".into());
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = recording_client(log.clone(), serde_json::to_value(&m).expect("json"), false);
    let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
    let job_api: Api<Job> = Api::namespaced(client, "apps");
    let mut job = owned_job("nas-primary-mf-1", &m);

    let folded = fold_job_outcome(
        &api,
        &job_api,
        "nas-primary",
        &m,
        MaintenanceMode::Full,
        &job,
        RunVerdict::Failed,
    )
    .await
    .expect("fold");
    assert_eq!(folded.and_then(|r| r.consecutive_failures), Some(2));
    let log_now = log.lock().expect("log").clone();
    assert_eq!(log_now.len(), 2, "status patch then Job stamp: {log_now:?}");
    assert_eq!(log_now[0].1["status"]["full"]["consecutiveFailures"], 2);
    assert!(
        log_now[1].0.ends_with("/jobs/nas-primary-mf-1"),
        "{log_now:?}"
    );
    assert_eq!(
        log_now[1].1["metadata"]["annotations"][RUN_OUTCOME_RECORDED_ANNOTATION],
        "Failed"
    );

    // Re-observing the stamped Job (every requeue until its TTL) is a no-op.
    job.metadata.annotations = Some(
        [(
            RUN_OUTCOME_RECORDED_ANNOTATION.to_string(),
            "Failed".to_string(),
        )]
        .into_iter()
        .collect(),
    );
    let again = fold_job_outcome(
        &api,
        &job_api,
        "nas-primary",
        &m,
        MaintenanceMode::Full,
        &job,
        RunVerdict::Failed,
    )
    .await
    .expect("fold");
    assert_eq!(again, None);
    assert_eq!(log.lock().expect("log").len(), 2, "no further writes");
}
