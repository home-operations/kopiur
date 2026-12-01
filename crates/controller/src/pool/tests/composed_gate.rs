use super::*;

// --- the composed gate: the uncapped path is free -------------------------

/// Records `"<METHOD> <path>"` per request; answers everything `404`. The
/// same `tower::service_fn` harness the `snapshot_policy` tests use.
fn recording_client(log: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> kube::Client {
    use http::Response;
    use kube::client::Body;
    let svc = tower::service_fn(move |req: http::Request<Body>| {
        let log = log.clone();
        async move {
            log.lock()
                .expect("log")
                .push(format!("{} {}", req.method(), req.uri().path()));
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(http::StatusCode::NOT_FOUND)
                    .header("content-type", "application/json")
                    .body(Body::from(b"{}".to_vec()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "default")
}

#[tokio::test]
async fn the_uncapped_gate_lists_nothing_and_reserves_nothing() {
    // The default install's contract: no LIST, no lock, no ledger entry —
    // one branch. A regression here would put a Job LIST and a mutex on every
    // backup reconcile in every install that never asked for a cap.
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = Context::test_context(recording_client(log.clone()));
    let verdict = admit_or_park(
        &ctx,
        POOL_A,
        "ns/one",
        PoolClass::Backup,
        PoolCaps::default(),
    )
    .await
    .expect("uncapped admits");
    assert!(matches!(
        verdict,
        LedgerVerdict::Admit { reservation: None }
    ));
    assert!(
        log.lock().expect("log").is_empty(),
        "the uncapped gate made API calls: {:?}",
        log.lock().expect("log"),
    );
    assert!(ctx.pool_admissions.outstanding().is_empty());
}

#[tokio::test]
async fn the_uncapped_restore_gate_lists_nothing_and_reserves_nothing() {
    // The restore path pays the same one branch on the default install: a
    // reservation only exists to protect a BUDGET, and there is none.
    // `None` here is "no cap", never "held".
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = Context::test_context(recording_client(log.clone()));
    let slot = reserve_slot(&ctx, POOL_A, "ns/restore", PoolCaps::default())
        .await
        .expect("uncapped reserves");
    assert!(slot.is_none());
    assert!(
        log.lock().expect("log").is_empty(),
        "the uncapped restore gate made API calls: {:?}",
        log.lock().expect("log"),
    );
    assert!(ctx.pool_admissions.outstanding().is_empty());
}

/// Answers every request with an EMPTY `JobList` — the pool a first-instant
/// admission actually observes, and the state both racers saw in the P1.
fn empty_job_list_client() -> kube::Client {
    use http::Response;
    use kube::client::Body;
    let svc = tower::service_fn(move |_req: http::Request<Body>| async move {
        let body = serde_json::json!({
            "apiVersion": "batch/v1",
            "kind": "JobList",
            "metadata": {},
            "items": [],
        })
        .to_string();
        Ok::<_, std::convert::Infallible>(
            Response::builder()
                .status(http::StatusCode::OK)
                .header("content-type", "application/json")
                .body(Body::from(body.into_bytes()))
                .expect("response"),
        )
    });
    kube::Client::new(svc, "default")
}

#[tokio::test]
async fn the_capped_restore_gate_records_the_applied_job_name_and_releases_on_drop() {
    // The holder key IS the Job's `namespace/name`, so the observed-Job
    // sweep can match it. A drifted key would leave a reservation only the
    // guard's `Drop` could clear — a slot silently short until then.
    let ctx = Context::test_context(empty_job_list_client());
    let slot = reserve_slot(&ctx, POOL_A, "backups/rst-populate", repo_cap(1))
        .await
        .expect("capped reserves")
        .expect("a cap was set, so a slot was taken");
    assert_eq!(
        ctx.pool_admissions.outstanding()[POOL_A],
        ["backups/rst-populate".to_string()]
            .into_iter()
            .collect::<BTreeSet<_>>(),
    );
    // While it is held, a concurrent backup at cap 1 parks on it.
    assert_eq!(
        park_counts(
            &admit_or_park(
                &ctx,
                POOL_A,
                "backups/nightly",
                PoolClass::Backup,
                repo_cap(1),
            )
            .await
            .expect("gate")
        ),
        Some((1, 1)),
    );
    drop(slot);
    assert!(ctx.pool_admissions.outstanding().is_empty());
}
