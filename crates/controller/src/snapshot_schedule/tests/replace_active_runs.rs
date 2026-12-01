use super::*;

/// The executor's contract, in order: live-verify, then STOP THE MOVER, then
/// stamp `pruned-by: replaced-run`, then delete the CR. Job-before-CR is the
/// load-bearing half — the finalizer releases immediately while
/// `status.snapshot` is absent (the normal mid-run state), so a CR deleted
/// first would be gone while its mover kept uploading.
#[tokio::test]
async fn replace_active_runs_stops_the_mover_then_stamps_and_deletes_the_cr() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = scripted_client(log.clone(), |method, path| {
        // The live-verify GET and the `pruned-by` stamp PATCH both need a
        // real `Snapshot` back; every delete (Job, ConfigMap, CR) answers
        // with a bare Status.
        if method != http::Method::DELETE && path.contains("/snapshots/") {
            (StatusCode::OK, live_snapshot_body("apps", "nightly-run"))
        } else {
            (StatusCode::OK, ok_status())
        }
    });
    let ctx = Context::test_context(client);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "apps");
    let schedule = schedule_fixture("apps", "nightly", ConcurrencyPolicy::Replace);

    let deleted = replace_active_runs(&ctx, &schedule, "apps", &api, &["nightly-run".to_string()])
        .await
        .expect("replacement succeeds");
    assert_eq!(deleted, vec!["nightly-run".to_string()]);

    let requests = log.lock().unwrap().clone();
    // 1. live verify (GET the Snapshot)
    assert!(
        requests[0].starts_with("GET ") && requests[0].ends_with("/snapshots/nightly-run"),
        "the live verify must come first: {requests:?}"
    );
    // 2. the mover Job — SAME name as the Snapshot — dies before the CR.
    let job_delete = requests
        .iter()
        .position(|r| r.starts_with("DELETE ") && r.contains("/jobs/nightly-run"))
        .expect("the mover Job must be deleted");
    // 3. the stamp, 4. the CR delete.
    let stamp = requests
        .iter()
        .position(|r| r.starts_with("PATCH ") && r.contains("/snapshots/nightly-run"))
        .expect("the pruned-by stamp must be applied");
    let cr_delete = requests
        .iter()
        .position(|r| r.starts_with("DELETE ") && r.contains("/snapshots/nightly-run"))
        .expect("the Snapshot CR must be deleted");
    assert!(
        job_delete < stamp && stamp < cr_delete,
        "order must be Job delete → stamp → CR delete, got {requests:?}"
    );
}

/// #382 C2: a victim the LIVE read says is gone (or terminating) is skipped
/// entirely — no Job delete, no stamp, no CR delete, and crucially no Event,
/// so a stale reflector snapshot cannot re-announce an already-replaced run.
#[tokio::test]
async fn replace_active_runs_skips_a_victim_that_is_already_gone() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = logging_client(
        log.clone(),
        StatusCode::NOT_FOUND,
        serde_json::json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure",
            "reason": "NotFound", "code": 404,
        }),
    );
    let ctx = Context::test_context(client);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "apps");
    let schedule = schedule_fixture("apps", "nightly", ConcurrencyPolicy::Replace);

    let deleted = replace_active_runs(&ctx, &schedule, "apps", &api, &["vanished".to_string()])
        .await
        .expect("a vanished victim is not an error");
    assert!(
        deleted.is_empty(),
        "a skipped victim must not be reported as replaced (no Event names it)"
    );
    let requests = log.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        1,
        "exactly one verify GET and nothing else, got {requests:?}"
    );
    assert!(requests[0].starts_with("GET "), "{requests:?}");
}

/// The live verify re-checks PHASE, not just existence. A `Running` victim
/// can commit its kopia snapshot and flip to `Succeeded` between the
/// (possibly store-derived) selection and this delete; cancelling it then
/// deletes the CR of a COMPLETED backup and leaves its snapshot unreferenced.
#[test]
fn still_replaceable_requires_the_victim_to_be_unfinished() {
    // Gone / terminating — the pre-existing #382 C2 rules.
    assert!(!still_replaceable(None));
    assert!(!still_replaceable(Some(&run_in_phase(
        "draining",
        Some(SnapshotPhase::Running),
        true
    ))));
    // Still in flight ⇒ cancellable.
    for unfinished in [
        None,
        Some(SnapshotPhase::Pending),
        Some(SnapshotPhase::Running),
    ] {
        assert!(
            still_replaceable(Some(&run_in_phase("live", unfinished.clone(), false))),
            "{unfinished:?}"
        );
    }
    // Finished after the selection ⇒ NOT cancellable. `Succeeded` is the
    // data-loss case this guard exists for.
    for finished in [
        SnapshotPhase::Succeeded,
        SnapshotPhase::Failed,
        SnapshotPhase::Deleting,
        SnapshotPhase::Discovered,
        SnapshotPhase::Unchanged,
        SnapshotPhase::Unknown("Quiescing".into()),
    ] {
        assert!(
            !still_replaceable(Some(&run_in_phase("done", Some(finished.clone()), false))),
            "{finished:?} must not be cancelled"
        );
    }
}

/// End-to-end through the executor: a victim that finished after selection
/// costs exactly one GET and is neither cancelled nor announced.
#[tokio::test]
async fn replace_active_runs_skips_a_victim_that_finished_after_selection() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut succeeded = live_snapshot_body("apps", "nightly-run");
    succeeded["status"] = serde_json::json!({ "phase": "Succeeded" });
    let client = scripted_client(log.clone(), move |_m, _p| {
        (StatusCode::OK, succeeded.clone())
    });
    let ctx = Context::test_context(client);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "apps");
    let schedule = schedule_fixture("apps", "nightly", ConcurrencyPolicy::Replace);

    let deleted = replace_active_runs(&ctx, &schedule, "apps", &api, &["nightly-run".to_string()])
        .await
        .expect("a finished victim is not an error");
    assert!(
        deleted.is_empty(),
        "a backup that completed after selection must never be cancelled"
    );
    let requests = log.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        1,
        "one verify GET, then nothing — no Job delete, no stamp, no CR delete: {requests:?}"
    );
    assert!(requests[0].starts_with("GET "), "{requests:?}");
}
