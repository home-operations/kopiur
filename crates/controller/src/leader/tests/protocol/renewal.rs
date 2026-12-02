use super::*;

/// Like [`mock_client`], but the responses listed for a given method are
/// consumed IN ORDER, the last one repeating forever — and each response
/// may be preceded by a stall.
///
/// [`mock_client`] can only express a permanent condition ("every PUT
/// 409s"). The interesting cases for a renew loop are the transient ones:
/// a conflict that clears, or an apiserver that goes quiet for a few
/// seconds and then answers. Those are exactly the failures the loop is
/// supposed to ride out, and they are unrepresentable without ordering.
fn scripted_client(
    responses: Vec<(&'static str, Duration, StatusCode, serde_json::Value)>,
    log: Arc<Mutex<Vec<Recorded>>>,
) -> Client {
    let responses = Arc::new(responses);
    let calls: Arc<Mutex<std::collections::HashMap<String, usize>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let svc = tower::service_fn(move |req: Request<Body>| {
        let responses = responses.clone();
        let calls = calls.clone();
        let log = log.clone();
        async move {
            let method = req.method().as_str().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("collect request body")
                .to_bytes();
            let body_json: serde_json::Value =
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            log.lock().unwrap().push((method.clone(), body_json));

            let for_method: Vec<_> = responses.iter().filter(|(m, ..)| *m == method).collect();
            assert!(
                !for_method.is_empty(),
                "unexpected {method} request in scripted mock"
            );
            let nth = {
                let mut calls = calls.lock().unwrap();
                let n = calls.entry(method).or_insert(0);
                let this = *n;
                *n += 1;
                this
            };
            let (_, stall, status, body) = for_method[nth.min(for_method.len() - 1)];

            if !stall.is_zero() {
                tokio::time::sleep(*stall).await;
            }
            let resp = Response::builder()
                .status(*status)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(body).unwrap()))
                .unwrap();
            Ok::<_, std::convert::Infallible>(resp)
        }
    });
    Client::new(svc, "test-ns")
}

#[tokio::test(start_paused = true)]
async fn renewal_task_completes_when_the_lease_is_stolen() {
    // The renewal loop's contract: completion == VERIFIED loss. The
    // observed Lease names a foreign holder, so the task must end (the
    // caller exits the process on it). Paused tokio time drives the
    // RENEW_PERIOD sleep instantly.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(
        vec![("GET", StatusCode::OK, lease_json(OTHER, 1, 7))],
        log.clone(),
    );
    let handle = spawn_renewal(client, election_cfg(), ME.to_string(), None);
    tokio::time::timeout(Duration::from_secs(60), handle)
        .await
        .expect("renewal task must complete once the lease is foreign-held")
        .expect("renewal task must not panic");
}

#[tokio::test(start_paused = true)]
async fn renewal_survives_a_spurious_conflict_while_still_holding() {
    // A CAS 409 while the Lease still names US (someone touched the
    // object between our GET and PUT) must NOT depose the leader — the
    // round retries inside its window and the next attempt succeeds.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = scripted_client(
        vec![
            ("GET", Duration::ZERO, StatusCode::OK, lease_json(ME, 1, 7)),
            // The first PUT conflicts; every later one succeeds.
            (
                "PUT",
                Duration::ZERO,
                StatusCode::CONFLICT,
                status_json(409, "Conflict"),
            ),
            ("PUT", Duration::ZERO, StatusCode::OK, lease_json(ME, 0, 7)),
        ],
        log.clone(),
    );
    let handle = spawn_renewal(client, election_cfg(), ME.to_string(), None);
    assert!(
        tokio::time::timeout(Duration::from_secs(120), handle)
            .await
            .is_err(),
        "a conflict that clears must not depose the leader"
    );
}

#[tokio::test(start_paused = true)]
async fn renewal_abdicates_when_conflicts_never_let_us_re_stamp() {
    // The other half of the conflict story, and a DELIBERATE behavior
    // change: an unending 409 loop is not survivable. While every CAS is
    // rejected our `renewTime` never advances, so a standby will claim
    // the Lease at LEASE_DURATION — retrying forever (the old behavior)
    // meant reconciling straight into the split brain the deadline
    // exists to prevent. Abdicate inside the window instead.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = mock_client(
        vec![
            ("GET", StatusCode::OK, lease_json(ME, 1, 7)),
            ("PUT", StatusCode::CONFLICT, status_json(409, "Conflict")),
        ],
        log.clone(),
    );
    let handle = spawn_renewal(client, election_cfg(), ME.to_string(), None);
    let lost = tokio::time::timeout(Duration::from_secs(60), handle)
        .await
        .expect("an unending conflict must abdicate, not spin forever")
        .expect("renewal task must not panic");
    assert!(
        matches!(lost, LeadershipLost::RenewFailed { .. }),
        "an unending conflict is a failed renew, not a verified peer takeover: {lost:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn renewal_survives_a_stall_shorter_than_the_renew_window() {
    // THE #319 REGRESSION TEST. A single slow-but-recoverable API call
    // must not depose the leader.
    //
    // The pre-fix loop used RENEW_DEADLINE as both the per-attempt
    // timeout and the abdication budget, and charged the inter-attempt
    // sleep against that same budget — so a stalled attempt tripped the
    // timeout at RENEW_PERIOD + RENEW_DEADLINE, which is unconditionally
    // past the budget, and the retry branch was dead code for every slow
    // failure. In production that meant ~15 process suicides a day off
    // ordinary API latency.
    //
    // The scenario, timed against the OLD constants (RENEW_PERIOD 5s,
    // one 10s attempt, budget measured from `last_ok`):
    //   t=5   attempt starts, 5s after the last success
    //   t=12  the slow call finally fails
    //         last_ok.elapsed() = 12 > RENEW_DEADLINE(10) -> ABDICATE
    //   t=14  ...the retry that would have succeeded never happened
    // and against the fixed loop (window opened at the round start,
    // per-attempt cap, sleep outside the budget):
    //   t=2   round opens, window [2,12]
    //   t=8   attempt 1 hits RENEW_ATTEMPT_TIMEOUT, still 4s of budget
    //   t=10  attempt 2 succeeds -> leadership retained
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = scripted_client(
        vec![
            // One slow failure...
            (
                "GET",
                Duration::from_secs(7),
                StatusCode::INTERNAL_SERVER_ERROR,
                status_json(500, "InternalError"),
            ),
            // ...then a healthy apiserver again.
            ("GET", Duration::ZERO, StatusCode::OK, lease_json(ME, 1, 7)),
            ("PUT", Duration::ZERO, StatusCode::OK, lease_json(ME, 0, 7)),
        ],
        log.clone(),
    );
    let handle = spawn_renewal(client, election_cfg(), ME.to_string(), None);
    assert!(
        tokio::time::timeout(Duration::from_secs(120), handle)
            .await
            .is_err(),
        "a stall shorter than the renew window must be retried, not abdicated"
    );
}

#[tokio::test(start_paused = true)]
async fn renewal_abdicates_when_the_apiserver_stalls_instead_of_hanging() {
    // regression (apiserver-outage incident): the renew ATTEMPT itself
    // had no timeout — against a connected-but-stalled apiserver the
    // `attempt.await` wedged forever, so the deadline check after it
    // never ran. Leadership was never abdicated while, in HA, a
    // standby claimed the expired Lease after 15s: split-brain
    // double-reconcile. A permanently stalled attempt must count as a
    // failed renew and abdicate when the window closes.
    //
    // The bound is TIGHT on both sides. The old 60s ceiling would have
    // sat quietly through a regression to 50s — and abdicating EARLY is
    // its own bug (it throws away leadership the window was meant to
    // protect), so the floor matters just as much.
    let start = Instant::now();
    let handle = spawn_renewal(hanging_client(), election_cfg(), ME.to_string(), None);
    let lost = tokio::time::timeout(
        RENEW_PERIOD + RENEW_DEADLINE + Duration::from_secs(1),
        handle,
    )
    .await
    .expect(
        "a stalled renew attempt must abdicate when the renew window closes, not \
                     hang leadership forever",
    )
    .expect("renewal task must not panic");
    let took = start.elapsed();
    assert!(
        took >= RENEW_DEADLINE,
        "abdicated after {took:?} — earlier than the {RENEW_DEADLINE:?} window it is \
                 supposed to spend retrying first"
    );
    assert!(
        matches!(lost, LeadershipLost::RenewFailed { .. }),
        "a stall is a failed renew, not a verified peer takeover: {lost:?}"
    );
    // And the window must have been SPENT retrying, not burned in one
    // attempt that happened to be bounded by the whole budget.
    let LeadershipLost::RenewFailed { attempts, .. } = lost else {
        unreachable!("asserted above")
    };
    assert!(
        attempts >= 2,
        "only {attempts} attempt in a {RENEW_DEADLINE:?} window — one hung attempt \
                 swallowed the whole budget, so nothing ever gets a second connection"
    );
}
