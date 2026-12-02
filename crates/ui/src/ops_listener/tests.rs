use super::*;

#[test]
fn a_fresh_process_is_not_ready_and_says_why() {
    let readiness = Readiness::new(false);
    assert_eq!(
        readiness.reasons(),
        vec!["impersonation-unavailable", "cache-not-ready"]
    );
}

#[test]
fn readiness_clears_only_when_every_subsystem_is_up() {
    let readiness = Readiness::new(false);
    readiness.impersonation_ok.store(true, Ordering::Relaxed);
    assert_eq!(readiness.reasons(), vec!["cache-not-ready"]);
    readiness.set_cache(CacheState::Synced);
    assert!(readiness.reasons().is_empty());
}

/// A deployment with the cache off has nothing to sync, so it must not be
/// held un-ready waiting for it. This is the arm that a `cache_ready` flag
/// nobody remembered to set would have got wrong forever.
#[test]
fn a_disabled_cache_never_holds_the_pod_un_ready() {
    let readiness = Readiness::new(false);
    readiness.impersonation_ok.store(true, Ordering::Relaxed);
    readiness.set_cache(CacheState::Disabled);
    assert!(readiness.reasons().is_empty());
}

/// Each way the cache can fail gets its own token, because the remediations
/// differ: wait, check RBAC and the CRDs, or read the logs. A single
/// `cache-not-ready` for all three would send every operator down the wrong
/// path two times out of three.
#[test]
fn every_cache_state_reports_a_distinct_reason_and_survives_a_round_trip() {
    let cases = [
        (CacheState::Disabled, None),
        (CacheState::Syncing, Some("cache-not-ready")),
        (CacheState::Synced, None),
        (CacheState::SyncTimedOut, Some("cache-sync-timed-out")),
        (CacheState::WatchEnded, Some("cache-watch-ended")),
    ];

    let readiness = Readiness::new(false);
    for (state, reason) in cases {
        readiness.set_cache(state);
        assert_eq!(readiness.cache(), state, "{state:?} must round-trip");
        assert_eq!(state.blocking_reason(), reason, "{state:?}");
    }

    let tokens: std::collections::BTreeSet<_> = cases
        .iter()
        .filter_map(|(s, _)| s.blocking_reason())
        .collect();
    assert_eq!(
        tokens.len(),
        3,
        "two states sharing a token would send an operator down the wrong path",
    );
}

/// A bind failure must come back as an error naming the env var that fixes
/// it, because `main` turns that error into the process's exit — a silently
/// missing ops port would leave the pod unprobeable but apparently healthy.
#[tokio::test]
async fn a_bind_failure_names_the_env_var_that_fixes_it() {
    // Hold the port so `serve_ops` cannot have it. Port 0 lets the OS pick a
    // free one, so this never collides with a real service or another test.
    let held = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("the test must be able to hold a port");
    let taken = held.local_addr().expect("a bound listener has an address");

    let metrics = Arc::new(UiMetrics::new(Arc::new(
        kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"),
    )));
    let err = serve_ops(taken, metrics, Arc::new(Readiness::new(false)))
        .await
        .expect_err("binding an address another socket holds must fail");

    // `{:#}` renders the whole anyhow chain: the context plus the OS error.
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains(crate::config::OPS_ADDR_ENV),
        "the error must name the env var to change, got: {rendered}"
    );
    assert!(
        rendered.contains(&taken.to_string()),
        "the error must name the address it could not bind, got: {rendered}"
    );
}

/// A backend-only build serves a stand-in page. That is a valid development
/// state — it is how `cargo run -p kopiur-ui` exercises the API half — so it
/// is REPORTED but never refuses traffic. Making it a 503 would mean a
/// checkout with no `web/dist` could not be reached at all, and a released
/// image cannot hit the case anyway (`KOPIUR_UI_REQUIRE_WEB=1` turns a
/// missing bundle into a build failure).
#[tokio::test]
async fn a_placeholder_web_bundle_is_reported_but_still_ready() {
    let readiness = Readiness::new(true);
    readiness.impersonation_ok.store(true, Ordering::Relaxed);
    readiness.set_cache(CacheState::Disabled);

    assert!(
        readiness.reasons().is_empty(),
        "a placeholder bundle must not gate traffic",
    );
    assert_eq!(readiness.notes(), vec!["web: placeholder"]);

    let (status, body) = readyz_body(readiness).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "ok (web: placeholder)\n");
}

/// The note rides along on a 503 too: an operator reading the probe output
/// gets the whole picture, not just whichever half is currently louder.
#[tokio::test]
async fn a_not_ready_answer_still_carries_its_notes() {
    let readiness = Readiness::new(true);
    readiness.set_cache(CacheState::SyncTimedOut);

    let (status, body) = readyz_body(readiness).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        "not ready: impersonation-unavailable, cache-sync-timed-out (web: placeholder)\n"
    );
}

/// Run the real `/readyz` handler and return what a probe would see.
async fn readyz_body(readiness: Readiness) -> (StatusCode, String) {
    let state = OpsState {
        metrics: Arc::new(UiMetrics::new(Arc::new(
            kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"),
        ))),
        readiness: Arc::new(readiness),
    };
    let response = readyz(State(state)).await.into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .expect("readyz body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf-8"))
}
