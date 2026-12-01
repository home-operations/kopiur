//! Request metrics labels and the request-body bound.

use super::*;

// --- metrics ----------------------------------------------------------------

/// The `route` label must be the matched TEMPLATE. Labelling the raw path would
/// make the series cardinality the size of the fleet — and an unmatched path is
/// caller-controlled, so anyone who can reach the port could mint series at will.
#[tokio::test]
async fn requests_are_counted_by_matched_route_template_not_by_path() {
    let (state, metrics) = state_from(header_mode_config());
    let router = app(state);

    let answer = send_to(
        router,
        as_alice("GET", "/api/v1/snapshots/prod/nightly-1")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_ne!(
        answer.status,
        StatusCode::NOT_FOUND,
        "sanity: the route is mounted, so a counter was recorded for it",
    );

    let exposition = String::from_utf8(metrics.gather()).expect("exposition is UTF-8");
    assert!(
        exposition.contains(r#"route="/api/v1/snapshots/{namespace}/{name}""#),
        "the label must be the route template:\n{exposition}",
    );
    assert!(
        !exposition.contains("nightly-1"),
        "no object name may ever reach a label:\n{exposition}",
    );
    assert!(
        exposition.contains(r#"identity_source="trusted-headers""#),
        "a header-mode deployment must be labelled as one:\n{exposition}",
    );
}

/// A request the identity layer refused is still counted, and still labelled
/// with how this deployment establishes identity — that counter is how a silent
/// downgrade to the anonymous identity becomes visible.
#[tokio::test]
async fn a_refused_request_is_counted_too() {
    let (state, metrics) = state_from(header_mode_config());
    let router = app(state);

    let answer = send_to(
        router,
        anonymous("GET", "/api/v1/gates")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);

    let exposition = String::from_utf8(metrics.gather()).expect("exposition is UTF-8");
    assert!(
        exposition.contains(r#"route="/api/v1/gates""#),
        "{exposition}"
    );
    assert!(exposition.contains(r#"status="401""#), "{exposition}");
}

/// An unmatched `/api` path is counted under one fixed label, never the path
/// itself: the path is exactly the part a stranger chooses.
#[tokio::test]
async fn an_unmatched_api_path_is_counted_under_a_fixed_label() {
    let (state, metrics) = state_from(header_mode_config());
    let router = app(state);

    send_to(
        router,
        anonymous("GET", "/api/v1/whatever-i-like-1234")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    let exposition = String::from_utf8(metrics.gather()).expect("exposition is UTF-8");
    assert!(
        !exposition.contains("whatever-i-like-1234"),
        "a caller-chosen path must never become a label:\n{exposition}",
    );
    assert!(
        exposition.contains(r#"route="/api/{*rest}""#),
        "the catch-all's own template is the honest label:\n{exposition}",
    );
}

// --- bounds -----------------------------------------------------------------

/// The body limit is the one bound an authenticated caller could otherwise use
/// to make the process allocate at will. 64 KiB is orders of magnitude more than
/// the biggest legitimate body (a `Restore` request with a PVC template), so
/// anything over it is a bug or an attack, and either way it must be refused
/// before the JSON is parsed.
#[tokio::test]
async fn an_oversized_request_body_is_refused() {
    let answer = send(
        as_alice("POST", "/api/v1/actions/suspend")
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header("sec-fetch-site", "same-origin")
            .body(Body::from(vec![b'x'; config::MAX_REQUEST_BODY_BYTES * 2]))
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        answer.header(CONTENT_TYPE),
        Some("application/problem+json"),
        "even a refusal at the edge speaks the crate's one error shape",
    );
}

/// A body under the limit gets past it and reaches the handler's own parsing —
/// which is what proves the limit is a limit rather than a blanket refusal — and
/// the problem it comes back with names the path the CALLER asked for.
#[tokio::test]
async fn a_body_within_the_limit_reaches_the_handler() {
    let answer = send(
        as_alice("POST", "/api/v1/actions/suspend")
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header("sec-fetch-site", "same-origin")
            .body(Body::from(
                r#"{"kind":"nonsense","namespace":"p","name":"x","suspended":true}"#,
            ))
            .expect("request"),
    )
    .await;

    assert_ne!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_ne!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(
        answer.problem().instance.as_deref(),
        Some("/api/v1/actions/suspend"),
        "a problem from inside the /api/v1 nest must name the path the CALLER asked for, not \
         the one axum rewrote it to",
    );
}
