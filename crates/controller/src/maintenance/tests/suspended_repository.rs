use super::*;

#[test]
fn a_suspended_repository_of_either_kind_holds_maintenance() {
    use crate::io::RepositoryAvailability as A;
    for kind in [
        RepositoryKind::Repository,
        RepositoryKind::ClusterRepository,
    ] {
        let rref = RepositoryRef {
            kind,
            name: "nas".into(),
            namespace: None,
        };
        assert_eq!(maintenance_hold(A::Available, &rref, "apps"), None);
        let (reason, _) = maintenance_hold(A::NotReady, &rref, "apps").expect("held");
        assert_eq!(reason, crate::consts::WAITING_FOR_REPOSITORY_REASON);
        let (reason, msg) = maintenance_hold(A::Suspended, &rref, "apps").expect("held");
        assert_eq!(reason, crate::consts::REPOSITORY_SUSPENDED_REASON);
        assert!(msg.contains("spec.suspend: false"), "{msg}");
    }
}

/// A [`jobs_client`] over `jobs` for the held-observation tests, recording
/// every PATCH body.
fn held_client(jobs: Vec<serde_json::Value>, maint: serde_json::Value) -> (kube::Client, PatchLog) {
    let log = PatchLog::default();
    let jobs = std::sync::Arc::new(std::sync::Mutex::new(jobs));
    (jobs_client(jobs, log.clone(), maint), log)
}

fn bodies(log: &PatchLog) -> Vec<serde_json::Value> {
    log.lock()
        .expect("log")
        .iter()
        .map(|(_, b)| b.clone())
        .collect()
}

/// PR #706 review (Greptile P2): the repository hold returned BEFORE the
/// due slot's Job was observed. A Job already running when the repository
/// was suspended (or went not-Ready) finishes on its own — and when it
/// YIELDED the lease it advances no `lastRunAt`, so only the controller's
/// `lastHandledAt` records the slot. Held, that record was never written;
/// once the Job's TTL reaped it, the unsuspend re-ran the same slot. The
/// hold must observe and record settled Jobs before it parks.
#[tokio::test]
async fn a_held_maintenance_still_records_a_slot_whose_job_finished() {
    let now = Utc::now();
    let earlier = (now - chrono::Duration::hours(3)).to_rfc3339();
    let status = MaintenanceStatus {
        quick: Some(handled_at(&earlier)),
        // Handled just now, so the yearly slot is not due on January 1st either.
        full: Some(run_at(&now.to_rfc3339())),
        ..Default::default()
    };
    // Quick hourly → its slot is due; full yearly → not due.
    let mut m = maint_with("0 * * * *", "0 0 1 1 *", Some(status));
    m.metadata.namespace = Some("apps".into());
    let (mode, slot) = due_mode(&m, now, None).expect("the quick slot is due");
    let job = maintenance_job_name("nas-primary", mode, slot);
    let finished = (now - chrono::Duration::minutes(1)).to_rfc3339();

    let (client, log) = held_client(
        vec![finished_job(&job, slot, true, &finished)],
        serde_json::to_value(&m).expect("maint json"),
    );
    let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
    let job_api: Api<Job> = Api::namespaced(client, "apps");
    observe_settled_runs(&api, &job_api, "nas-primary", &m, None, now)
        .await
        .expect("observe");

    let patches = bodies(&log);
    assert!(
        patches
            .iter()
            .any(|p| p["status"]["quick"]["lastHandledAt"].is_string()),
        "the finished slot must be recorded while held: {patches:?}"
    );
    // #871: the success outcome is folded from the Job (exactly once,
    // stamped) even while held.
    assert!(
        patches
            .iter()
            .any(|p| p["status"]["quick"]["lastOutcome"] == "Succeeded"
                && p["status"]["quick"]["consecutiveFailures"] == 0),
        "the success outcome must be folded while held: {patches:?}"
    );
    // The hold keeps precedence: no Ready/conditions write while held.
    assert!(
        patches.iter().all(|p| p["status"]["conditions"].is_null()),
        "a held Maintenance must not rewrite Ready: {patches:?}"
    );
}

/// The manual-run half of the same defect: a manual Job that finished while
/// held must be answered `Succeeded`, not left `Running` until its TTL reaps
/// it and the unsuspend reports `ManualRunOutcomeLost` for a run that worked.
#[tokio::test]
async fn a_held_maintenance_still_answers_a_manual_run_whose_job_finished() {
    let now = Utc::now();
    let requested = "2026-06-11T12:00:00Z";
    let recent = (now - chrono::Duration::minutes(5)).to_rfc3339();
    let status = MaintenanceStatus {
        quick: Some(run_at(&recent)),
        full: Some(run_at(&recent)),
        manual_run: Some(kopiur_api::ManualRunStatus {
            requested_at: Some(requested.into()),
            mode: Some(kopiur_api::ManualRunMode::Quick),
            phase: Some(kopiur_api::ManualRunPhase::Running),
            completed_at: None,
        }),
        ..Default::default()
    };
    let mut m = maint_with("0 0 1 1 *", "0 0 1 1 *", Some(status));
    m.metadata.namespace = Some("apps".into());
    m.metadata.annotations = Some(
        [(
            crate::consts::RUN_REQUESTED_ANNOTATION.to_string(),
            requested.to_string(),
        )]
        .into(),
    );
    let at = DateTime::parse_from_rfc3339(requested)
        .unwrap()
        .with_timezone(&Utc);
    let job = manual_job_name("nas-primary", kopiur_api::ManualRunMode::Quick, at);
    let finished = (now - chrono::Duration::minutes(1)).to_rfc3339();

    let (client, log) = held_client(
        vec![finished_job(&job, at, true, &finished)],
        serde_json::to_value(&m).expect("maint json"),
    );
    let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
    let job_api: Api<Job> = Api::namespaced(client, "apps");
    observe_settled_runs(&api, &job_api, "nas-primary", &m, None, now)
        .await
        .expect("observe");

    let patches = bodies(&log);
    assert!(
        patches
            .iter()
            .any(|p| p["status"]["manualRun"]["phase"] == "Succeeded"),
        "the finished manual run must be answered while held: {patches:?}"
    );
    // #871: folded into the quick outcome once, and the Job stamped so a
    // repeat observation cannot fold it again.
    assert!(
        patches
            .iter()
            .any(|p| p["status"]["quick"]["lastOutcome"] == "Succeeded"),
        "the manual run must be folded into its mode's outcome: {patches:?}"
    );
    assert!(
        patches.iter().any(|p| p["metadata"]["annotations"]
            [crate::consts::RUN_OUTCOME_RECORDED_ANNOTATION]
            == "Succeeded"),
        "the Job must carry the exactly-once marker: {patches:?}"
    );
}
