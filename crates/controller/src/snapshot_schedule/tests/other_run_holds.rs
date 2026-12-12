use super::*;

/// Drive `reconcile_inner` for `schedule` (pinned to a DUE slot) with the
/// Snapshot store primed with `rows`. Snapshot reads/applies answer with a
/// real `Snapshot` so a fire can complete; returns every request made.
async fn reconcile_with_rows(
    schedule: SnapshotSchedule,
    rows: Vec<Snapshot>,
) -> Vec<(String, serde_json::Value)> {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = body_recording_client(log.clone(), |method, path| {
        if path.contains("/snapshotpolicies/") {
            return (StatusCode::OK, policy_body("apps", "pg"));
        }
        if path.contains("/repositories/") {
            return (
                StatusCode::OK,
                repository_body("apps", "repo", serde_json::json!({})),
            );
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

/// A schedule under `policy` whose pinned slot is DUE.
fn due_schedule(policy: ConcurrencyPolicy) -> SnapshotSchedule {
    let mut s = inheriting_pinned_schedule(None);
    s.spec.schedule.concurrency_policy = policy;
    s.status
        .as_mut()
        .and_then(|st| st.next_schedule.as_mut())
        .unwrap()
        .at = Some((Utc::now() - chrono::Duration::minutes(5)).to_rfc3339());
    s
}

fn mints(requests: &[(String, serde_json::Value)]) -> Vec<&str> {
    requests
        .iter()
        .map(|(l, _)| l.as_str())
        .filter(|l| l.starts_with("PATCH ") && l.contains("/snapshots/"))
        .collect()
}

/// **#584, end to end.** A `Forbid` schedule's slot comes due while a manual
/// `snapshot now` of the same policy is still running. Pre-fix the gate only
/// looked at the schedule's own children and fired beside it. Now the slot
/// is held, the condition names the blocking Snapshot, and one Normal event
/// says why.
#[tokio::test]
async fn forbid_holds_a_due_slot_behind_a_manual_run_of_the_same_policy() {
    let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    let requests = reconcile_with_rows(due_schedule(ConcurrencyPolicy::Forbid), vec![manual]).await;
    assert!(
        mints(&requests).is_empty(),
        "Forbid must not fire beside a manual run: {:?}",
        mints(&requests)
    );
    let status = status_patch(&requests).expect("entering the hold writes status");
    assert!(
        status.get("nextSchedule").is_none(),
        "the pin is kept: {status}"
    );
    let held = status["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "HeldByOtherRun")
        .expect("HeldByOtherRun condition");
    assert_eq!(held["status"], "True");
    assert!(
        held["message"]
            .as_str()
            .unwrap()
            .contains("Snapshot apps/pg-manual-1")
    );
    assert!(
        requests.iter().any(|(l, _)| l.contains("/events")),
        "a Normal event says why the slot is held"
    );
}

/// A brand-new schedule (no `nextSchedule` pin yet) with `runOnCreate`.
fn fresh_run_on_create_schedule(policy: ConcurrencyPolicy) -> SnapshotSchedule {
    let mut s = inheriting_pinned_schedule(None);
    s.spec.schedule.concurrency_policy = policy;
    s.spec.schedule.run_on_create = true;
    s.status = None;
    s
}

/// #584 (PR review): the `runOnCreate` first fire must honour `Forbid` too. A
/// fresh schedule created while a manual run of its policy is `Running` holds
/// instead of starting a second mover, records `HeldByOtherRun`, and does NOT
/// pin — so the creation run still happens once the manual run finishes.
#[tokio::test]
async fn run_on_create_holds_behind_a_running_manual_run_of_the_same_policy() {
    for policy in [ConcurrencyPolicy::Forbid, ConcurrencyPolicy::Replace] {
        let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
        let requests =
            reconcile_with_rows(fresh_run_on_create_schedule(policy), vec![manual]).await;
        assert!(
            mints(&requests).is_empty(),
            "{policy:?}: runOnCreate must not fire beside a manual run: {:?}",
            mints(&requests)
        );
        let lines: Vec<&str> = requests.iter().map(|(l, _)| l.as_str()).collect();
        assert!(
            !lines.iter().any(|l| l.starts_with("DELETE ")),
            "{policy:?}: never cancels a run it does not own: {lines:?}"
        );
        let status = status_patch(&requests).expect("entering the hold writes status");
        assert!(
            status.get("nextSchedule").is_none() && status.get("lastSchedule").is_none(),
            "{policy:?}: no pin and no lastSchedule, so the creation run fires later: {status}"
        );
        let held = status["conditions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["type"] == "HeldByOtherRun")
            .expect("HeldByOtherRun condition");
        assert_eq!(held["status"], "True");
        assert!(lines.iter().any(|l| l.contains("/events")), "{lines:?}");
    }
}

/// Already holding: the recorded `HeldByOtherRun` and a current generation make
/// the 15s re-check a no-op — no status write and no repeated event.
#[tokio::test]
async fn a_recorded_run_on_create_hold_is_patch_and_event_free() {
    let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    let first = reconcile_with_rows(
        fresh_run_on_create_schedule(ConcurrencyPolicy::Forbid),
        vec![manual.clone()],
    )
    .await;
    let recorded = status_patch(&first).expect("the hold is recorded");
    let mut held = fresh_run_on_create_schedule(ConcurrencyPolicy::Forbid);
    held.status = Some(serde_json::from_value(recorded).expect("the recorded status decodes"));
    let again = reconcile_with_rows(held, vec![manual]).await;
    let lines: Vec<&str> = again.iter().map(|(l, _)| l.as_str()).collect();
    assert!(mints(&again).is_empty(), "{lines:?}");
    assert!(status_patch(&again).is_none(), "no status write: {lines:?}");
    assert!(
        !lines.iter().any(|l| l.contains("/events")),
        "no repeat event: {lines:?}"
    );
}

/// The runOnCreate hold is policy-gated and run-gated like a pinned slot's:
/// `Allow` fires beside the manual run, and with no foreign run every policy
/// fires its creation run.
#[tokio::test]
async fn run_on_create_fires_under_allow_or_with_no_running_foreign_run() {
    let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    let requests = reconcile_with_rows(
        fresh_run_on_create_schedule(ConcurrencyPolicy::Allow),
        vec![manual],
    )
    .await;
    assert_eq!(mints(&requests).len(), 1, "{:?}", mints(&requests));
    let pending = manual_run("pg-manual-2", "pg", Some(SnapshotPhase::Pending));
    let requests = reconcile_with_rows(
        fresh_run_on_create_schedule(ConcurrencyPolicy::Forbid),
        vec![pending],
    )
    .await;
    assert_eq!(
        mints(&requests).len(),
        1,
        "a Pending foreign run does not hold: {:?}",
        mints(&requests)
    );
}

/// The hold is about the SAME policy: a manual run of another policy does
/// not hold the slot, which fires normally.
#[tokio::test]
async fn forbid_fires_beside_a_manual_run_of_a_different_policy() {
    let other = manual_run("redis-manual-1", "redis", Some(SnapshotPhase::Running));
    let requests = reconcile_with_rows(due_schedule(ConcurrencyPolicy::Forbid), vec![other]).await;
    assert_eq!(mints(&requests).len(), 1, "{:?}", mints(&requests));
}

/// `Replace` never cancels a run it does not own. With its own prior run AND
/// a manual run in flight, it deletes nothing and fires nothing: the whole
/// slot waits for the manual run, then replaces its own run as usual.
#[tokio::test]
async fn replace_holds_behind_a_foreign_run_and_deletes_nothing() {
    let mut own = run_in_phase("nightly-prior", Some(SnapshotPhase::Running), false);
    own.metadata.namespace = Some("apps".into());
    own.metadata.labels = Some(BTreeMap::from([(
        crate::consts::SCHEDULE_LABEL.to_string(),
        "nightly".to_string(),
    )]));
    own.spec.policy_ref = Some(PolicyRef {
        name: "pg".into(),
        namespace: None,
    });
    let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    for rows in [vec![manual.clone()], vec![own, manual]] {
        let requests = reconcile_with_rows(due_schedule(ConcurrencyPolicy::Replace), rows).await;
        let lines: Vec<&str> = requests.iter().map(|(l, _)| l.as_str()).collect();
        assert!(
            !lines.iter().any(|l| l.starts_with("DELETE ")),
            "Replace must never cancel anything while a foreign run holds: {lines:?}"
        );
        assert!(mints(&requests).is_empty(), "{lines:?}");
        let status = status_patch(&requests).expect("the hold is recorded");
        let held = status["conditions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["type"] == "HeldByOtherRun")
            .unwrap()
            .clone();
        assert_eq!(held["status"], "True");
    }
}

/// The hold is transition-gated and self-clearing: while it is already
/// recorded, a still-running manual run raises no second event; once the
/// manual run finishes, the held slot fires and the condition clears.
#[tokio::test]
async fn the_other_run_hold_events_once_and_clears_when_the_run_finishes() {
    let held = |mut s: SnapshotSchedule| {
        let (conds, _) = schedule_ready_status(
            &s,
            None,
            Some(ScheduleHold::OtherRun("pg-manual-1")),
            None,
            &no_runs(),
            Default::default(),
        );
        s.status.as_mut().unwrap().conditions = serde_json::from_value(conds).unwrap();
        s
    };
    let schedule = held(due_schedule(ConcurrencyPolicy::Forbid));
    let running = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    let requests = reconcile_with_rows(schedule.clone(), vec![running]).await;
    assert!(mints(&requests).is_empty());
    assert!(
        !requests.iter().any(|(l, _)| l.contains("/events")),
        "an already-recorded hold must not re-event every requeue"
    );

    let done = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Succeeded));
    let requests = reconcile_with_rows(schedule, vec![done]).await;
    assert_eq!(
        mints(&requests).len(),
        1,
        "the held slot fires once it is free"
    );
    let status = status_patch(&requests).unwrap();
    let cond = status["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "HeldByOtherRun")
        .unwrap()
        .clone();
    assert_eq!(cond["status"], "False");
}

/// Drive `reconcile_inner` `passes` times for `schedule` with the repository
/// unreadable, so every pass resolves `Degraded`. Returns every request made.
async fn degraded_passes(
    schedule: SnapshotSchedule,
    rows: Vec<Snapshot>,
    passes: usize,
) -> Vec<(String, serde_json::Value)> {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = body_recording_client(log.clone(), |method, path| {
        if path.contains("/snapshotpolicies/") {
            return (StatusCode::OK, policy_body("apps", "pg"));
        }
        if path.contains("/repositories/") {
            return (StatusCode::INTERNAL_SERVER_ERROR, ok_status());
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
    for _ in 0..passes {
        reconcile_inner(&schedule, &ctx)
            .await
            .expect("a degraded pass must not fail the reconcile");
    }
    log.lock().unwrap().clone()
}

/// A `Degraded` pass writes no status, so it must not emit the hold event
/// either: the event is gated on the recorded condition, and an unrecorded one
/// would re-event every 15s requeue for as long as the referent is unreadable.
#[tokio::test]
async fn a_degraded_pass_neither_records_nor_events_the_other_run_hold() {
    let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    let requests = degraded_passes(due_schedule(ConcurrencyPolicy::Forbid), vec![manual], 3).await;
    let lines: Vec<&str> = requests.iter().map(|(l, _)| l.as_str()).collect();
    assert!(mints(&requests).is_empty(), "{lines:?}");
    assert!(status_patch(&requests).is_none(), "{lines:?}");
    assert!(
        !lines.iter().any(|l| l.contains("/events")),
        "no hold event on a degraded pass: {lines:?}"
    );
}

/// Same guard for `Replace` held behind its own parked run (1s requeue).
#[tokio::test]
async fn a_degraded_pass_neither_records_nor_events_the_parked_run_hold() {
    let mut own = parked_run("nightly-prior", Some(SnapshotPhase::Pending));
    own.metadata.namespace = Some("apps".into());
    own.metadata.labels = Some(BTreeMap::from([(
        crate::consts::SCHEDULE_LABEL.to_string(),
        "nightly".to_string(),
    )]));
    own.spec.policy_ref = Some(PolicyRef {
        name: "pg".into(),
        namespace: None,
    });
    let requests = degraded_passes(due_schedule(ConcurrencyPolicy::Replace), vec![own], 3).await;
    let lines: Vec<&str> = requests.iter().map(|(l, _)| l.as_str()).collect();
    assert!(mints(&requests).is_empty(), "{lines:?}");
    assert!(!lines.iter().any(|l| l.starts_with("DELETE ")), "{lines:?}");
    assert!(
        !lines.iter().any(|l| l.contains("/events")),
        "no hold event on a degraded pass: {lines:?}"
    );
}

/// `Allow` is unchanged: it runs beside anything.
#[tokio::test]
async fn allow_still_fires_beside_a_manual_run() {
    let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    let requests = reconcile_with_rows(due_schedule(ConcurrencyPolicy::Allow), vec![manual]).await;
    assert_eq!(mints(&requests).len(), 1, "{:?}", mints(&requests));
}
