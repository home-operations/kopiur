//! The request timeout budget: which routes are timed and how a timeout is reported.

use super::*;

/// The timed half really does time out, and what comes back is a problem
/// document rather than the bare 408 `tower_http::timeout` would produce: a
/// timeout is the refusal a person is most likely to actually see, and it
/// has to say that the work may still be running.
///
/// A tiny budget over a handler that sleeps, which is exactly what the
/// router does with a 30-second one.
#[tokio::test]
async fn a_handler_that_outruns_its_budget_is_a_timeout_problem() {
    use axum::routing::get;

    let router = Router::new()
        .route(
            "/api/v1/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                "never reached"
            }),
        )
        .layer(axum::middleware::from_fn(|req, next| {
            with_timeout(Duration::from_millis(20), req, next)
        }));

    let response = router
        .oneshot(
            HttpRequest::builder()
                .uri("/api/v1/slow")
                .body(ReqBody::empty())
                .expect("test request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json"),
        "the SPA switches on the content type to decide whether a body is an error",
    );

    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let problem: kopiur_ui_model::problem::Problem =
        serde_json::from_slice(&body).expect("problem+json");
    assert_eq!(problem.r#type, "urn:kopiur:problem:timeout");
    assert_eq!(problem.instance.as_deref(), Some("/api/v1/slow"));
}

/// `…/file` is deliberately NOT behind [`api_timeout`], because a legitimate
/// multi-gigabyte restore outlives any budget that is still useful for a JSON
/// call. Asserted on the routers themselves: the download route is in the
/// untimed half and nothing else is.
#[test]
fn only_the_download_route_is_exempt_from_the_timeout() {
    let untimed = format!("{:?}", browse::router_untimed());
    assert!(untimed.contains("/file"), "{untimed}");
    for timed_only in ["/tree", "/session"] {
        assert!(
            !untimed.contains(timed_only),
            "{timed_only} must stay behind the request timeout: {untimed}",
        );
    }
    let timed = format!("{:?}", browse::router());
    assert!(
        !timed.contains("/file"),
        "the download must not be registered twice: {timed}",
    );
}

#[test]
fn the_timeout_problem_names_the_budget_and_what_it_means() {
    let error = timed_out("/api/v1/graph", Duration::from_secs(30));
    assert_eq!(error.0.status, 504);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:timeout");
    assert!(error.0.what.contains("30"), "{}", error.0.what);
    assert!(error.0.what.contains("/api/v1/graph"), "{}", error.0.what);
    assert!(
        error.0.why.contains("may still be running"),
        "a timeout must not imply the work was undone: {}",
        error.0.why
    );
    assert_eq!(error.0.instance.as_deref(), Some("/api/v1/graph"));
}

/// A TCP listener that accepts the handshake and never answers.
///
/// The kernel completes the connection into the accept backlog, so a client
/// connects successfully and then waits for a response that never comes —
/// which is what a request stuck on a wedged apiserver looks like, and the
/// only way to make a real handler outrun a deadline without a fake clock.
fn black_hole() -> (tokio::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    let addr = listener
        .local_addr()
        .expect("a bound listener has an address");
    listener
        .set_nonblocking(true)
        .expect("tokio requires a non-blocking listener");
    let listener = tokio::net::TcpListener::from_std(listener).expect("adopt the std listener");
    (listener, format!("http://{addr}/"))
}

/// Drive one request against a wedged cluster on a **paused** clock, jumping
/// well past `budget` between polls, and report whether an answer ever came.
///
/// This is the exact discriminator the wall-clock version could not be. With
/// time paused, a `tokio::time::timeout` fires the instant the clock passes
/// its deadline while the black-hole IO never resolves — so "did a response
/// arrive?" answers "is this route timed?" with no race in either direction,
/// and in zero wall time. The wall-clock version asserted that *its own*
/// timer expired first, which load pushes toward passing: a timeout wrongly
/// applied to `…/file` could have been missed on a busy machine. A false
/// green is worse than a flake, because nothing ever draws attention to it.
///
/// The first poll is what registers both the IO wait and (if the route is
/// timed) the timer, so the clock is only advanced after it.
async fn answer_after_advancing(
    router: Router,
    request: HttpRequest<ReqBody>,
    budget: Duration,
) -> Option<axum::response::Response> {
    let call = router.oneshot(request);
    futures::pin_mut!(call);

    // A handful of rounds: hyper needs several polls to get through connect
    // and the request write before it settles on the response read, and each
    // `advance` yields so the reactor can deliver readiness in between.
    for _ in 0..16 {
        if let std::task::Poll::Ready(response) = futures::poll!(call.as_mut()) {
            return Some(response.expect("the router is infallible"));
        }
        tokio::time::advance(budget * 4).await;
    }
    None
}

/// The REAL composition carries the timeout on the timed half.
///
/// `a_handler_that_outruns_its_budget_is_a_timeout_problem` proves the
/// middleware works; it mounts its own router, so deleting the `route_layer`
/// in `api_surface` would leave it green. This drives `app_with` — the same
/// function `app` calls — against a handler that really does hang, so the
/// assertion is about where the layer was applied.
#[tokio::test(start_paused = true)]
async fn the_timed_half_of_the_real_router_times_out() {
    let (_listener, url) = black_hole();
    let bounds = ApiBounds {
        timeout: Duration::from_millis(50),
        max_concurrent: 256,
    };
    let router = app_with(test_state_at(&url), bounds);

    let response = answer_after_advancing(
        router,
        HttpRequest::builder()
            .uri("/api/v1/snapshots/media/nightly-1/tree")
            .body(ReqBody::empty())
            .expect("test request"),
        bounds.timeout,
    )
    .await
    .expect("a timed route must answer once the clock passes its budget");

    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let problem: kopiur_ui_model::problem::Problem =
        serde_json::from_slice(&body).expect("problem+json");
    assert_eq!(problem.r#type, "urn:kopiur:problem:timeout");
    assert_eq!(
        problem.instance.as_deref(),
        Some("/api/v1/snapshots/media/nightly-1/tree"),
        "the instance must name the path the caller asked for",
    );
}

/// …and `…/file` really is exempt from it.
///
/// The mirror of the test above: same setup, same clock advance, and the
/// answer must be that no answer ever came. Under a paused clock that is an
/// exact statement — a timeout applied here would fire the moment the clock
/// passed the budget — rather than a race between two wall-clock durations.
#[tokio::test(start_paused = true)]
async fn the_download_route_of_the_real_router_is_not_timed() {
    let (_listener, url) = black_hole();
    let bounds = ApiBounds {
        timeout: Duration::from_millis(50),
        max_concurrent: 256,
    };
    let router = app_with(test_state_at(&url), bounds);

    let answered = answer_after_advancing(
        router,
        HttpRequest::builder()
            .uri("/api/v1/snapshots/media/nightly-1/file?path=a.txt")
            .header("sec-fetch-site", "same-origin")
            .body(ReqBody::empty())
            .expect("test request"),
        bounds.timeout,
    )
    .await;

    assert!(
        answered.is_none(),
        "…/file must outlive the request budget — a legitimate multi-gigabyte restore \
             outruns any fixed deadline, so this route bounds itself on progress instead. \
             It answered: {:?}",
        answered.map(|response| response.status()),
    );
}

/// The timeout is **outside** the concurrency limit: a request that cannot
/// get a permit is still refused within its own budget.
///
/// This is the ordering Major-2 was about, and the one thing the two tests
/// above cannot see — with the layers swapped they stay green, because the
/// handler never completes either way. Here the difference is total:
///
/// * timeout outside (correct): the budget starts when the request arrives,
///   so it fires while the request is still queued in `poll_ready` → 504.
/// * timeout inside (wrong): `poll_ready` blocks before `with_timeout` is
///   ever polled, so no timer exists → the request waits forever, and a
///   saturated server grows an unbounded backlog instead of shedding.
///
/// The single permit is held by a **download**, which is exempt from the
/// timeout and therefore holds it for as long as the wedged cluster keeps it
/// waiting — there is no other way to occupy a permit indefinitely.
#[tokio::test(start_paused = true)]
async fn a_request_queued_for_a_permit_still_times_out() {
    let (_listener, url) = black_hole();
    let bounds = ApiBounds {
        timeout: Duration::from_millis(50),
        max_concurrent: 1,
    };
    let router = app_with(test_state_at(&url), bounds);

    let hog = tokio::spawn(
        router.clone().oneshot(
            HttpRequest::builder()
                .uri("/api/v1/snapshots/media/nightly-1/file?path=big.tar")
                .header("sec-fetch-site", "same-origin")
                .body(ReqBody::empty())
                .expect("test request"),
        ),
    );
    // Let the download take the only permit before the second request
    // arrives; it then never gives it back.
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }

    let response = answer_after_advancing(
        router,
        HttpRequest::builder()
            .uri("/api/v1/snapshots/media/nightly-1/tree")
            .body(ReqBody::empty())
            .expect("test request"),
        bounds.timeout,
    )
    .await
    .expect(
        "a request queued for a permit must still be refused within its budget; with the \
             concurrency limit outside the timeout it would wait forever instead",
    );

    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    hog.abort();
}
