//! The API/SPA boundary and the headers each side carries.

use super::*;

// --- the API/SPA boundary ---------------------------------------------------

#[tokio::test]
async fn an_unknown_api_path_is_a_404_problem_not_the_spa() {
    // Deliberately WITHOUT identity headers. An honest 404 is what tells an
    // operator their bundle and their backend disagree; answering 401 here would
    // send them hunting a proxy problem that does not exist. That is the whole
    // reason the identity layer goes on with `route_layer`.
    let answer = send(
        anonymous("GET", "/api/v1/nope")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(
        answer.header(CONTENT_TYPE),
        Some("application/problem+json")
    );
    let problem = answer.problem();
    assert_eq!(
        problem.r#type, "urn:kopiur:problem:not-found",
        "one problem vocabulary across the crate, not an https: URL here and URNs everywhere \
         else",
    );
    assert_eq!(problem.instance.as_deref(), Some("/api/v1/nope"));
    assert!(problem.fix.contains("reload"), "{}", problem.fix);
}

#[tokio::test]
async fn an_unknown_browser_path_is_the_spa() {
    let answer = send(
        anonymous("GET", "/unknown-path")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.header(CONTENT_TYPE),
        Some("text/html"),
        "a deep link is the client-side router's job, not a 404",
    );
}

// --- headers ----------------------------------------------------------------

#[tokio::test]
async fn every_api_response_carries_the_security_headers() {
    // Four paths across all three routers and both sides of the timeout split,
    // and both a refusal and a 404 — a header applied to one half only is
    // exactly the regression this catches.
    for uri in [
        "/api/v1/gates",
        "/api/v1/snapshots/media/nightly-1/tree",
        "/api/v1/snapshots/media/nightly-1/file?path=a.txt",
        "/api/v1/nope",
    ] {
        let answer = send(anonymous("GET", uri).body(Body::empty()).expect("request")).await;

        assert_eq!(answer.header(CACHE_CONTROL), Some("no-store"), "{uri}");
        assert_eq!(answer.header(X_FRAME_OPTIONS), Some("DENY"), "{uri}");
        assert_eq!(
            answer.header(X_CONTENT_TYPE_OPTIONS),
            Some("nosniff"),
            "{uri}"
        );
        let csp = answer
            .header(CONTENT_SECURITY_POLICY)
            .unwrap_or_else(|| panic!("{uri} must carry a CSP"));
        assert!(
            csp.contains("frame-ancestors 'none'"),
            "{uri} must forbid embedding: {csp}",
        );
        assert_eq!(
            answer.header(REFERRER_POLICY),
            Some("same-origin"),
            "{uri}: Kopiur URLs carry namespaces and object names",
        );
    }
}

/// `Cache-Control` is the one header that is `/api`-only. `no-store` on the
/// bundle would re-download the content-hashed assets on every navigation,
/// defeating the year-long `immutable` those hashes exist for.
#[tokio::test]
async fn only_cache_control_is_scoped_to_the_api() {
    let answer = send(
        anonymous("GET", "/unknown-path")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.header(CACHE_CONTROL), Some("no-cache"));
    assert_eq!(
        answer.header(REFERRER_POLICY),
        Some("same-origin"),
        "the referrer policy is about the URL, not the body",
    );
}

/// The app **shell** is the document an attacker frames, so the framing and
/// sniffing headers must reach the HTML, not only the JSON. Scoping them to
/// `/api` would have hardened the half nobody frames and left the half they do.
///
/// `GET /` — the entry point a browser actually loads — plus a deep link, which
/// serves the same document through the SPA fallback.
#[tokio::test]
async fn the_spa_shell_carries_the_framing_and_sniffing_headers() {
    for uri in ["/", "/snapshots/prod/nightly-1"] {
        let answer = send(anonymous("GET", uri).body(Body::empty()).expect("request")).await;

        assert_eq!(answer.status, StatusCode::OK, "{uri}");
        assert_eq!(answer.header(CONTENT_TYPE), Some("text/html"), "{uri}");
        assert_eq!(answer.header(X_FRAME_OPTIONS), Some("DENY"), "{uri}");
        assert_eq!(
            answer.header(X_CONTENT_TYPE_OPTIONS),
            Some("nosniff"),
            "{uri}"
        );
        let csp = answer
            .header(CONTENT_SECURITY_POLICY)
            .unwrap_or_else(|| panic!("{uri} must carry a CSP"));
        assert!(
            csp.contains("frame-ancestors 'none'"),
            "{uri} must forbid embedding: {csp}",
        );
    }
}
