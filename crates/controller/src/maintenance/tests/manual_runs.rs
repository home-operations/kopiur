use super::*;

// --- manual (annotation-requested) runs -----------------------------------

fn maint_with_annotations(
    annotations: &[(&str, &str)],
    manual_status: Option<kopiur_api::ManualRunStatus>,
) -> Maintenance {
    let mut m: Maintenance = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": "maint", "namespace": "ns" },
        "spec": {
            "repository": { "kind": "Repository", "name": "repo" },
            "schedule": { "quick": { "cron": "0 */6 * * *" }, "full": { "cron": "0 3 * * *" } },
            "ownership": { "owner": "test" }
        }
    }))
    .expect("maintenance fixture");
    if !annotations.is_empty() {
        m.metadata.annotations = Some(
            annotations
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
    }
    if let Some(manual) = manual_status {
        m.status = Some(kopiur_api::MaintenanceStatus {
            manual_run: Some(manual),
            ..Default::default()
        });
    }
    m
}

#[test]
fn manual_run_request_parses_annotations_and_defaults_to_quick() {
    use crate::consts::{RUN_MODE_ANNOTATION, RUN_REQUESTED_ANNOTATION};
    let m = maint_with_annotations(&[(RUN_REQUESTED_ANNOTATION, "2026-06-11T12:00:00Z")], None);
    let (at, mode) = manual_run_request(&m).expect("ok").expect("requested");
    assert_eq!(
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "2026-06-11T12:00:00Z"
    );
    assert_eq!(
        mode,
        kopiur_api::ManualRunMode::Quick,
        "mode defaults to quick"
    );

    let m = maint_with_annotations(
        &[
            (RUN_REQUESTED_ANNOTATION, "2026-06-11T12:00:00Z"),
            (RUN_MODE_ANNOTATION, "full"),
        ],
        None,
    );
    let (_, mode) = manual_run_request(&m).expect("ok").expect("requested");
    assert_eq!(mode, kopiur_api::ManualRunMode::Full);
}

#[test]
fn manual_run_request_dedupes_an_answered_timestamp_but_not_a_new_one() {
    use crate::consts::RUN_REQUESTED_ANNOTATION;
    let answered = kopiur_api::ManualRunStatus {
        requested_at: Some("2026-06-11T12:00:00Z".into()),
        mode: Some(kopiur_api::ManualRunMode::Quick),
        phase: Some(kopiur_api::ManualRunPhase::Succeeded),
        completed_at: Some("2026-06-11T12:01:00Z".into()),
    };
    // Same timestamp, terminal phase: handled — a no-op.
    let m = maint_with_annotations(
        &[(RUN_REQUESTED_ANNOTATION, "2026-06-11T12:00:00Z")],
        Some(answered.clone()),
    );
    assert!(manual_run_request(&m).expect("ok").is_none());

    // A NEW timestamp re-arms the trigger.
    let m = maint_with_annotations(
        &[(RUN_REQUESTED_ANNOTATION, "2026-06-11T13:00:00Z")],
        Some(answered.clone()),
    );
    assert!(manual_run_request(&m).expect("ok").is_some());

    // A Running phase is NOT deduped here (the reconcile body resolves the
    // in-flight Job / lost-outcome cases).
    let running = kopiur_api::ManualRunStatus {
        phase: Some(kopiur_api::ManualRunPhase::Running),
        completed_at: None,
        ..answered.clone()
    };
    let m = maint_with_annotations(
        &[(RUN_REQUESTED_ANNOTATION, "2026-06-11T12:00:00Z")],
        Some(running),
    );
    assert!(manual_run_request(&m).expect("ok").is_some());

    // A phase written by a NEWER operator is NOT an answer this build can vouch
    // for, so the request is re-driven (idempotent: the Job name is keyed on the
    // request timestamp) rather than silently dropped.
    let unknown = kopiur_api::ManualRunStatus {
        phase: Some(kopiur_api::ManualRunPhase::Unknown("Queued".into())),
        completed_at: None,
        ..answered
    };
    let m = maint_with_annotations(
        &[(RUN_REQUESTED_ANNOTATION, "2026-06-11T12:00:00Z")],
        Some(unknown),
    );
    assert!(manual_run_request(&m).expect("ok").is_some());
}

#[test]
fn manual_run_request_rejects_garbage_with_a_fix() {
    use crate::consts::{RUN_MODE_ANNOTATION, RUN_REQUESTED_ANNOTATION};
    let m = maint_with_annotations(&[(RUN_REQUESTED_ANNOTATION, "yesterday")], None);
    let err = manual_run_request(&m).expect_err("bad timestamp");
    let msg = err.to_string();
    assert!(msg.contains("must be an RFC3339 timestamp"), "{msg}");
    assert!(msg.contains("kubectl kopiur maintenance run"), "{msg}");

    let m = maint_with_annotations(
        &[
            (RUN_REQUESTED_ANNOTATION, "2026-06-11T12:00:00Z"),
            (RUN_MODE_ANNOTATION, "FULL"),
        ],
        None,
    );
    let msg = manual_run_request(&m).expect_err("bad mode").to_string();
    assert!(msg.contains("must be `quick` or `full`"), "{msg}");
}

#[test]
fn manual_job_names_never_collide_with_cron_slot_names() {
    let at = DateTime::parse_from_rfc3339("2026-06-11T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let manual_q = manual_job_name("maint", kopiur_api::ManualRunMode::Quick, at);
    let manual_f = manual_job_name("maint", kopiur_api::ManualRunMode::Full, at);
    let cron_q = maintenance_job_name("maint", MaintenanceMode::Quick, at);
    let cron_f = maintenance_job_name("maint", MaintenanceMode::Full, at);
    let names = [&manual_q, &manual_f, &cron_q, &cron_f];
    let unique: std::collections::BTreeSet<_> = names.iter().collect();
    assert_eq!(unique.len(), 4, "{names:?}");
    assert!(manual_q.contains("-mq-"), "{manual_q}");
    assert!(manual_f.contains("-mf-"), "{manual_f}");
    // Long CR names stay within the budget.
    let long = "m".repeat(80);
    assert!(manual_job_name(&long, kopiur_api::ManualRunMode::Full, at).len() <= 52);
}

/// M6: `spec.ownership.ownerAliases` must ride the mover work spec verbatim —
/// without it, a Maintenance whose lease moved to a cluster-qualified format
/// would see kopia's still-recorded legacy owner as foreign and yield forever.
#[test]
fn maintenance_op_threads_owner_and_aliases_from_ownership() {
    let mut m = maint_with("0 */6 * * *", "0 3 * * *", None);
    m.spec.ownership.owner = "kopiur/east/prod/nas-primary".into();
    m.spec.ownership.owner_aliases = vec!["kopiur/prod/nas-primary".into()];
    m.spec.ownership.takeover_policy = TakeoverPolicy::PromptCondition;
    let op = maintenance_op(&m, MaintenanceMode::Full);
    assert_eq!(op.mode, MaintenanceMode::Full);
    assert_eq!(op.owner, "kopiur/east/prod/nas-primary");
    assert_eq!(
        op.owner_aliases,
        vec!["kopiur/prod/nas-primary".to_string()]
    );
    assert_eq!(op.takeover_policy, TakeoverPolicy::PromptCondition);

    // No aliases configured (the pre-M6 shape): the op carries none.
    let plain = maint_with("0 */6 * * *", "0 3 * * *", None);
    assert!(
        maintenance_op(&plain, MaintenanceMode::Quick)
            .owner_aliases
            .is_empty()
    );
}

// --- #871: a manual run is folded BEFORE it is answered ---------------------

fn terminal(phase: kopiur_api::ManualRunPhase) -> kopiur_api::ManualRunStatus {
    kopiur_api::ManualRunStatus {
        requested_at: Some("2026-06-11T12:00:00Z".into()),
        mode: Some(kopiur_api::ManualRunMode::Quick),
        phase: Some(phase),
        completed_at: Some("2026-06-11T12:05:00Z".into()),
    }
}

async fn settle(
    phase: kopiur_api::ManualRunPhase,
    fail_fold: bool,
) -> (bool, Vec<(String, serde_json::Value)>) {
    let mut m = maint_with_annotations(&[], None);
    m.metadata.namespace = Some("apps".into());
    let log = PatchLog::default();
    let client = recording_client(
        log.clone(),
        serde_json::to_value(&m).expect("json"),
        fail_fold,
    );
    let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
    let job_api: Api<Job> = Api::namespaced(client, "apps");
    let mut job = Job::default();
    job.metadata.name = Some("maint-mq-1".into());
    let ok = settle_manual_job(&api, &job_api, "maint", &m, &job, terminal(phase))
        .await
        .is_ok();
    let log = log.lock().expect("log").clone();
    (ok, log)
}

#[tokio::test]
async fn a_failed_fold_leaves_the_manual_run_unanswered() {
    let (ok, log) = settle(kopiur_api::ManualRunPhase::Failed, true).await;
    assert!(!ok, "the fold's transient error must surface");
    assert!(
        log.iter().all(|(_, b)| b["status"]["manualRun"].is_null()),
        "status.manualRun must stay unanswered so the run is retried: {log:?}"
    );
    assert!(
        log.iter().all(|(p, _)| !p.contains("/jobs/")),
        "the Job must not be stamped before its outcome is folded: {log:?}"
    );
}

#[tokio::test]
async fn a_manual_run_is_folded_then_stamped_then_answered() {
    let (ok, log) = settle(kopiur_api::ManualRunPhase::Failed, false).await;
    assert!(ok);
    let at = |pred: &dyn Fn(&(String, serde_json::Value)) -> bool| {
        log.iter()
            .position(pred)
            .unwrap_or_else(|| panic!("missing write in {log:?}"))
    };
    let fold = at(&|(_, b)| b["status"]["quick"]["lastOutcome"] == "Failed");
    let stamp = at(&|(p, _)| p.contains("/jobs/"));
    let answer = at(&|(_, b)| b["status"]["manualRun"]["phase"] == "Failed");
    assert!(
        fold < stamp && stamp < answer,
        "order fold<stamp<answer: {log:?}"
    );
}
