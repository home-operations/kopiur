use super::*;

/// The edge `reconfirm` is really given in production: our last
/// successful renew was one `RENEW_PERIOD + RENEW_DEADLINE` round ago,
/// so only the const-asserted MARGIN is left — not a fresh interval.
fn margin_edge() -> Instant {
    Instant::now() + (LEASE_DURATION - (RENEW_PERIOD + RENEW_DEADLINE))
}

#[tokio::test(start_paused = true)]
async fn reconfirm_accepts_only_a_lease_that_still_names_us() {
    // The proof the re-campaign path rests on: a takeover must overwrite
    // holderIdentity, and we write nothing while out of contact, so our
    // own identity still being there means no peer claimed.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(
        vec![
            ("GET", StatusCode::OK, lease_json(ME, 12, 7)),
            ("PUT", StatusCode::OK, lease_json(ME, 0, 7)),
        ],
        log.clone(),
    );
    assert_eq!(
        reconfirm(&client, &election_cfg(), ME, margin_edge()).await,
        Reconfirmed::StillOurs
    );
    // And it must actually re-stamp, not just look: a reconfirm that
    // reads without writing leaves the Lease ageing out underneath us.
    let log = log.lock().unwrap();
    assert!(
        log.iter().any(|(m, _)| m == "PUT"),
        "reconfirm must re-stamp renewTime, not merely observe: {log:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn reconfirm_gives_up_when_a_peer_holds_the_lease() {
    // THE REVIEW FIX (#324). `sole_replica` is point-in-time, so a peer
    // can start right after it answers — a rollout does exactly that.
    // The old path called `acquire`, which STANDS BY behind a peer, so
    // the deposed leader would have sat in standby while its reconcilers
    // kept running: an unbounded split brain, not a transient one.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(
        vec![("GET", StatusCode::OK, lease_json(OTHER, 1, 8))],
        log.clone(),
    );
    let outcome = reconfirm(&client, &election_cfg(), ME, margin_edge()).await;
    assert!(
        matches!(outcome, Reconfirmed::Lost(_)),
        "a foreign holder must be fatal, never a standby: {outcome:?}"
    );
    // Read-only: it must not try to steal the Lease back.
    let log = log.lock().unwrap();
    assert!(
        !log.iter().any(|(m, _)| m == "PUT"),
        "reconfirm must never write over a peer's Lease: {log:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn reconfirm_gives_up_on_an_unheld_or_absent_lease() {
    // Unheld is just as unprovable as foreign-held: someone could have
    // claimed AND released while we were blind.
    let log = Arc::new(Mutex::new(Vec::new()));
    let unheld = serde_json::json!({
        "apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
        "metadata": { "name": "kopiur-leader", "namespace": "test-ns",
                      "resourceVersion": "42" },
        "spec": { "leaseDurationSeconds": 15, "leaseTransitions": 9 }
    });
    let client = mock_client(vec![("GET", StatusCode::OK, unheld)], log.clone());
    assert!(matches!(
        reconfirm(&client, &election_cfg(), ME, margin_edge()).await,
        Reconfirmed::Lost(_)
    ));

    let client = mock_client(
        vec![("GET", StatusCode::NOT_FOUND, status_json(404, "NotFound"))],
        Arc::new(Mutex::new(Vec::new())),
    );
    assert!(matches!(
        reconfirm(&client, &election_cfg(), ME, margin_edge()).await,
        Reconfirmed::Lost(_)
    ));
}

#[tokio::test(start_paused = true)]
async fn reconfirm_never_outlives_the_margin() {
    // THE SECOND REVIEW FIX (#324). An earlier revision gave reconfirm a
    // FRESH lease_duration measured from now. That runs ~12s past the
    // point a standby may legitimately claim — the const-asserted margin
    // guarantees abdication at RENEW_PERIOD + RENEW_DEADLINE precisely
    // BECAUSE a peer cannot claim until LEASE_DURATION, and restarting
    // the clock threw that guarantee away while reconcilers kept running.
    //
    // What is actually left is the margin, and nothing more.
    let margin = LEASE_DURATION - (RENEW_PERIOD + RENEW_DEADLINE);
    let start = Instant::now();
    let outcome = tokio::time::timeout(
        LEASE_DURATION,
        reconfirm(&hanging_client(), &election_cfg(), ME, start + margin),
    )
    .await
    .expect("reconfirm must be bounded, not hang while reconcilers run");
    assert!(matches!(outcome, Reconfirmed::Lost(_)), "{outcome:?}");

    let spent = start.elapsed();
    assert!(
        spent >= margin,
        "gave up after {spent:?} without spending its {margin:?} margin"
    );
    assert!(
        spent < LEASE_DURATION - (RENEW_PERIOD + RENEW_DEADLINE) + RETRY_PERIOD,
        "reconfirm ran {spent:?}, past the {margin:?} margin — a standby may already \
                 have claimed the Lease while our reconcilers were still running"
    );
}

#[test]
fn the_margin_is_what_reconfirm_may_spend() {
    // Pin the relationship the fix rests on, so a future timing change
    // cannot silently hand reconfirm a budget it is not entitled to.
    let worst_case_abdication = RENEW_PERIOD + RENEW_DEADLINE;
    let margin = LEASE_DURATION - worst_case_abdication;
    assert!(
        !margin.is_zero(),
        "no margin left for reconfirm; it must then never run at all"
    );
    assert!(
        worst_case_abdication + margin <= LEASE_DURATION,
        "renew round + reconfirm must not outlive the lease duration"
    );
}
