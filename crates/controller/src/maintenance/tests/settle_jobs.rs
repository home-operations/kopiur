use super::*;

// --- #871 (PR #876 review): fold every completed Job, not only the due slot's --

use crate::consts::{READY_CONDITION, RUN_OUTCOME_RECORDED_ANNOTATION};
use kopiur_api::common::{ReadinessMode, ReadinessSpec, RunVerdict};
use kopiur_api::consts::LAST_RUN_SUCCEEDED_CONDITION;

type Jobs = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

/// An hourly-quick Maintenance whose quick block says the mover already ran at
/// `last_run_at` (it writes that BEFORE its Job completes), with an optional
/// recorded quick failure streak.
fn bumped_maint(last_run_at: DateTime<Utc>, failed_streak: Option<i64>) -> Maintenance {
    let quick = RunStatus {
        last_run_at: Some(last_run_at.to_rfc3339()),
        last_outcome: failed_streak.map(|_| RunVerdict::Failed),
        consecutive_failures: failed_streak,
        ..Default::default()
    };
    let mut m = maint_with(
        "0 * * * *",
        "0 0 1 1 *",
        Some(MaintenanceStatus {
            quick: Some(quick),
            ..Default::default()
        }),
    );
    m.metadata.namespace = Some("apps".into());
    m.spec.readiness = Some(ReadinessSpec {
        mode: ReadinessMode::RunOutcome,
        failure_threshold: 1,
    });
    m
}

fn hour_slot(now: DateTime<Utc>, hours_ago: i64) -> DateTime<Utc> {
    let t = now - chrono::Duration::hours(hours_ago);
    DateTime::from_timestamp(t.timestamp() - t.timestamp() % 3600, 0).expect("slot")
}

fn quick_job(slot: DateTime<Utc>, succeeded: bool) -> serde_json::Value {
    let name = maintenance_job_name("nas-primary", MaintenanceMode::Quick, slot);
    let finished = (slot + chrono::Duration::minutes(5)).to_rfc3339();
    finished_job(&name, slot, succeeded, &finished)
}

async fn settle(m: &Maintenance, jobs: &Jobs, log: &PatchLog) {
    let client = jobs_client(
        jobs.clone(),
        log.clone(),
        serde_json::to_value(m).expect("json"),
    );
    let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
    let job_api: Api<Job> = Api::namespaced(client, "apps");
    settle_completed_jobs(&api, &job_api, "nas-primary", m)
        .await
        .expect("settle");
}

fn job_stamps(log: &PatchLog) -> Vec<(String, serde_json::Value)> {
    log.lock()
        .expect("log")
        .iter()
        .filter(|(path, _)| path.contains("/jobs/"))
        .map(|(path, body)| {
            let stamp = body["metadata"]["annotations"][RUN_OUTCOME_RECORDED_ANNOTATION].clone();
            (path.clone(), stamp)
        })
        .collect()
}

fn outcome_patches(log: &PatchLog) -> Vec<serde_json::Value> {
    log.lock()
        .expect("log")
        .iter()
        .map(|(_, body)| body["status"]["quick"].clone())
        .filter(|q| !q["lastOutcome"].is_null())
        .collect()
}

/// `(status, reason)` of `type_` in the LAST conditions write.
fn last_condition(log: &PatchLog, type_: &str) -> (String, String) {
    let log = log.lock().expect("log");
    let conds = log
        .iter()
        .rev()
        .find_map(|(_, body)| body["status"]["conditions"].as_array().cloned())
        .expect("a conditions write");
    let c = conds
        .iter()
        .find(|c| c["type"] == type_)
        .unwrap_or_else(|| panic!("no {type_} in {conds:?}"));
    (
        c["status"].as_str().unwrap_or_default().into(),
        c["reason"].as_str().unwrap_or_default().into(),
    )
}

#[tokio::test]
async fn success_is_folded_even_after_mover_bumped_last_run_at() {
    let now = Utc::now();
    let slot = hour_slot(now, 1);
    // The mover bumped lastRunAt during the run, so the due slot has moved
    // past the completed Job's: the slot-keyed observation never sees it.
    let m = bumped_maint(slot + chrono::Duration::minutes(1), Some(2));
    let q = MaintenanceMode::Quick;
    let next_quick = slot_for(&m, q, mode_after(&m, q, now), None).expect("slot");
    assert!(
        next_quick > slot,
        "precondition: the completed Job's slot is no longer the due one"
    );
    let jobs: Jobs = std::sync::Arc::new(std::sync::Mutex::new(vec![quick_job(slot, true)]));
    let log = PatchLog::default();
    settle(&m, &jobs, &log).await;

    let outcomes = outcome_patches(&log);
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0]["lastOutcome"], "Succeeded");
    assert_eq!(outcomes[0]["consecutiveFailures"], 0, "streak reset");
    assert_eq!(last_condition(&log, LAST_RUN_SUCCEEDED_CONDITION).0, "True");
    assert_eq!(last_condition(&log, READY_CONDITION).0, "True");
    let stamps = job_stamps(&log);
    assert_eq!(stamps.len(), 1, "stamped exactly once: {stamps:?}");
    assert_eq!(stamps[0].1, "Succeeded");

    // The next pass sees the stamped Job and folds nothing more.
    settle(&m, &jobs, &log).await;
    assert_eq!(outcome_patches(&log).len(), 1);
    assert_eq!(job_stamps(&log).len(), 1);
}

#[tokio::test]
async fn failure_then_success_clears_streak_across_slots() {
    let now = Utc::now();
    let (failed_slot, ok_slot) = (hour_slot(now, 2), hour_slot(now, 1));
    // Pass 1: the earlier slot's Job failed (the mover bumped lastRunAt).
    let m = bumped_maint(failed_slot + chrono::Duration::minutes(1), None);
    let jobs: Jobs =
        std::sync::Arc::new(std::sync::Mutex::new(vec![quick_job(failed_slot, false)]));
    let log = PatchLog::default();
    settle(&m, &jobs, &log).await;
    let outcomes = outcome_patches(&log);
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0]["lastOutcome"], "Failed");
    assert_eq!(outcomes[0]["consecutiveFailures"], 1);
    assert_eq!(
        last_condition(&log, LAST_RUN_SUCCEEDED_CONDITION).0,
        "False"
    );
    assert_eq!(last_condition(&log, READY_CONDITION).0, "False");

    // Pass 2: the NEXT slot's run succeeded; the mover bumped lastRunAt past
    // it before the Job completed. Its success must clear the failure.
    let m = bumped_maint(ok_slot + chrono::Duration::minutes(1), Some(1));
    jobs.lock().expect("jobs").push(quick_job(ok_slot, true));
    let log = PatchLog::default();
    settle(&m, &jobs, &log).await;
    let outcomes = outcome_patches(&log);
    assert_eq!(
        outcomes.len(),
        1,
        "only the new Job is folded: {outcomes:?}"
    );
    assert_eq!(outcomes[0]["lastOutcome"], "Succeeded");
    assert_eq!(outcomes[0]["consecutiveFailures"], 0);
    assert_eq!(last_condition(&log, LAST_RUN_SUCCEEDED_CONDITION).0, "True");
    assert_eq!(
        last_condition(&log, READY_CONDITION).0,
        "True",
        "RunOutcome readiness recovers"
    );
}

#[tokio::test]
async fn stamped_jobs_are_not_refolded() {
    let now = Utc::now();
    let slot = hour_slot(now, 1);
    let m = bumped_maint(slot + chrono::Duration::minutes(1), Some(2));
    let mut job = quick_job(slot, true);
    job["metadata"]["annotations"][RUN_OUTCOME_RECORDED_ANNOTATION] = "Succeeded".into();
    let jobs: Jobs = std::sync::Arc::new(std::sync::Mutex::new(vec![job]));
    let log = PatchLog::default();
    settle(&m, &jobs, &log).await;
    assert!(outcome_patches(&log).is_empty(), "{:?}", log.lock());
    assert!(job_stamps(&log).is_empty(), "{:?}", log.lock());
}

/// Upgrade path: Jobs still pending (unstamped, within their TTL) from before
/// the upgrade are folded in completion order — a success older than
/// `lastHandledAt` IS folded, and a later failure still lands on top of it.
#[tokio::test]
async fn upgrade_folds_pending_jobs_in_order() {
    let now = Utc::now();
    let (ok_slot, failed_slot) = (hour_slot(now, 3), hour_slot(now, 2));
    let mut m = bumped_maint(failed_slot + chrono::Duration::minutes(1), None);
    m.status
        .as_mut()
        .unwrap()
        .quick
        .as_mut()
        .unwrap()
        .last_handled_at = Some((ok_slot + chrono::Duration::minutes(10)).to_rfc3339());
    // Listed newest first, to prove the fold sorts by completion.
    let jobs: Jobs = std::sync::Arc::new(std::sync::Mutex::new(vec![
        quick_job(failed_slot, false),
        quick_job(ok_slot, true),
    ]));
    let log = PatchLog::default();
    settle(&m, &jobs, &log).await;
    let outcomes = outcome_patches(&log);
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert_eq!(outcomes[0]["lastOutcome"], "Succeeded");
    assert_eq!(outcomes[0]["consecutiveFailures"], 0);
    assert_eq!(outcomes[1]["lastOutcome"], "Failed");
    assert_eq!(outcomes[1]["consecutiveFailures"], 1);
    let stamps: Vec<_> = job_stamps(&log).into_iter().map(|(_, v)| v).collect();
    assert_eq!(stamps, vec!["Succeeded", "Failed"]);
    assert_eq!(
        last_condition(&log, LAST_RUN_SUCCEEDED_CONDITION).0,
        "False"
    );
}

/// PR #876 review: a `Maintenance` deleted and recreated under the same name
/// sees its predecessor's Jobs (same name label; ownerRef GC is async). Those
/// must neither fold an outcome nor be stamped: an old failure would
/// otherwise stall the new resource before its first run.
#[tokio::test]
async fn jobs_of_a_recreated_namesake_are_not_folded() {
    let now = Utc::now();
    let slot = hour_slot(now, 1);
    let m = bumped_maint(slot + chrono::Duration::minutes(1), None);
    let mut old = quick_job(slot, false);
    old["metadata"]["ownerReferences"] = serde_json::json!([maint_owner_ref("uid-predecessor")]);
    let jobs: Jobs = std::sync::Arc::new(std::sync::Mutex::new(vec![old]));
    let log = PatchLog::default();
    settle(&m, &jobs, &log).await;
    assert!(outcome_patches(&log).is_empty(), "{:?}", log.lock());
    assert!(job_stamps(&log).is_empty(), "{:?}", log.lock());
    assert_eq!(
        last_condition(&log, LAST_RUN_SUCCEEDED_CONDITION).0,
        "Unknown",
        "no run of THIS Maintenance has completed"
    );

    // The slot-keyed fold refuses it too (manual settle, hold, wedged paths).
    let parsed: Job = serde_json::from_value(jobs.lock().expect("jobs")[0].clone()).expect("job");
    let client = jobs_client(
        jobs.clone(),
        log.clone(),
        serde_json::to_value(&m).expect("json"),
    );
    let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
    let job_api: Api<Job> = Api::namespaced(client, "apps");
    let folded = fold_job_outcome(
        &api,
        &job_api,
        "nas-primary",
        &m,
        MaintenanceMode::Quick,
        &parsed,
        RunVerdict::Failed,
    )
    .await
    .expect("fold");
    assert_eq!(folded, None);
    assert!(job_stamps(&log).is_empty());
}

#[test]
fn ownership_is_the_controlling_maintenance_uid() {
    let m = bumped_maint(Utc::now(), None);
    assert!(owned_by_maintenance(&owned_job("j", &m), &m));
    let foreign: Job = serde_json::from_value(serde_json::json!({ "metadata": {
        "name": "j", "ownerReferences": [maint_owner_ref("uid-other")] } }))
    .expect("job");
    assert!(!owned_by_maintenance(&foreign, &m));
    let mut not_controller = owned_job("j", &m);
    not_controller.metadata.owner_references.as_mut().unwrap()[0].controller = None;
    assert!(!owned_by_maintenance(&not_controller, &m));
    let mut no_uid = m.clone();
    no_uid.metadata.uid = None;
    assert!(!owned_by_maintenance(&owned_job("j", &m), &no_uid));
    assert!(!owned_by_maintenance(&Job::default(), &m));
}

#[test]
fn pending_outcomes_are_oldest_first_and_skip_running_and_stamped() {
    let now = Utc::now();
    let (a, b, c) = (hour_slot(now, 3), hour_slot(now, 2), hour_slot(now, 1));
    let parse = |v: serde_json::Value| serde_json::from_value::<Job>(v).expect("job");
    let mut stamped = quick_job(a, true);
    stamped["metadata"]["annotations"][RUN_OUTCOME_RECORDED_ANNOTATION] = "Succeeded".into();
    let mut running = quick_job(a, true);
    running["metadata"]["name"] = "nas-primary-q-0".into();
    running["status"] = serde_json::json!({});
    let manual_at = b + chrono::Duration::minutes(1);
    let manual = finished_job(
        &manual_job_name("nas-primary", kopiur_api::ManualRunMode::Full, manual_at),
        manual_at,
        false,
        &(b + chrono::Duration::minutes(30)).to_rfc3339(),
    );
    let jobs: Vec<Job> = [
        quick_job(c, true),
        manual,
        stamped,
        running,
        quick_job(b, false),
    ]
    .into_iter()
    .map(parse)
    .collect();
    let pending = pending_outcomes(&bumped_maint(now, None), &jobs);
    let got: Vec<_> = pending
        .iter()
        .map(|p| (p.kind, p.verdict.clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            (RunKind::Cron(MaintenanceMode::Quick), RunVerdict::Failed),
            (
                RunKind::Manual(kopiur_api::ManualRunMode::Full),
                RunVerdict::Failed
            ),
            (RunKind::Cron(MaintenanceMode::Quick), RunVerdict::Succeeded),
        ]
    );
}

#[test]
fn job_run_kind_matches_long_truncated_names() {
    let cr = "a-very-long-maintenance-name-that-overflows-the-job-name-budget";
    let slot = hour_slot(Utc::now(), 1);
    for kind in [
        RunKind::Cron(MaintenanceMode::Quick),
        RunKind::Cron(MaintenanceMode::Full),
        RunKind::Manual(kopiur_api::ManualRunMode::Quick),
        RunKind::Manual(kopiur_api::ManualRunMode::Full),
    ] {
        let name = match kind {
            RunKind::Cron(mode) => maintenance_job_name(cr, mode, slot),
            RunKind::Manual(mode) => manual_job_name(cr, mode, slot),
        };
        let mut job = Job::default();
        job.metadata.name = Some(name);
        job.metadata.annotations = Some(
            [(
                crate::consts::MAINTENANCE_SLOT_ANNOTATION.to_string(),
                slot.to_rfc3339(),
            )]
            .into(),
        );
        assert_eq!(job_run_kind(cr, &job), Some(kind));
    }
    // No slot annotation: not attributable.
    let mut job = Job::default();
    job.metadata.name = Some(maintenance_job_name(cr, MaintenanceMode::Quick, slot));
    assert_eq!(job_run_kind(cr, &job), None);
}
