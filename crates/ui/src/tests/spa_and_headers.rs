//! Routing between the API and the SPA, the security headers and CORS.

use super::*;

#[tokio::test]
async fn an_unmounted_api_path_is_a_problem_json_404_not_the_spa() {
    let response = app(test_state())
        .oneshot(
            HttpRequest::builder()
                .uri("/api/v1/nothing-here")
                .body(ReqBody::empty())
                .expect("test request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json"),
        "an API call must never be answered with the SPA's HTML"
    );

    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let problem: kopiur_ui_model::problem::Problem =
        serde_json::from_slice(&body).expect("problem+json");
    assert_eq!(problem.status, 404);
    assert_eq!(
        problem.r#type, "urn:kopiur:problem:not-found",
        "one problem vocabulary, not two"
    );
    assert_eq!(problem.instance.as_deref(), Some("/api/v1/nothing-here"));
    assert!(
        !problem.fix.is_empty(),
        "every problem carries a remediation"
    );
}

#[tokio::test]
async fn a_browser_route_falls_through_to_the_spa() {
    let response = app(test_state())
        .oneshot(
            HttpRequest::builder()
                .uri("/snapshots/prod/nightly-1")
                .body(ReqBody::empty())
                .expect("test request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html"),
        "deep links are handled by the client-side router, not by a 404"
    );
}

/// `Cache-Control` is the ONE header scoped to `/api`. `no-store` on the SPA
/// would re-download the content-hashed bundle on every navigation — the
/// exact opposite of what the year-long `immutable` on `assets/` is for.
///
/// The framing and sniffing headers go the other way: the app **shell** is
/// the document an attacker wants to iframe, so scoping those to the JSON
/// API would have protected the half nobody frames and left the half they do.
#[tokio::test]
async fn the_spa_keeps_its_caching_but_still_carries_the_framing_headers() {
    let response = app(test_state())
        .oneshot(
            HttpRequest::builder()
                .uri("/snapshots/prod/nightly-1")
                .body(ReqBody::empty())
                .expect("test request"),
        )
        .await
        .expect("response");

    let header = |name: header::HeaderName| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };

    assert_eq!(
        header(header::CACHE_CONTROL),
        Some("no-cache".to_string()),
        "the SPA keeps static_files' own caching policy"
    );
    assert_eq!(
        header(header::X_FRAME_OPTIONS),
        Some(config::X_FRAME_OPTIONS.to_string()),
    );
    assert_eq!(
        header(header::X_CONTENT_TYPE_OPTIONS),
        Some(config::X_CONTENT_TYPE_OPTIONS.to_string()),
    );
    assert_eq!(
        header(header::CONTENT_SECURITY_POLICY),
        Some(config::CONTENT_SECURITY_POLICY.to_string()),
        "the shell is what frame-ancestors 'none' has to protect",
    );
    assert_eq!(
        header(header::REFERRER_POLICY),
        Some(config::REFERRER_POLICY.to_string()),
        "Kopiur URLs carry namespaces and object names",
    );
}

#[test]
fn cors_is_off_unless_an_origin_is_named_and_never_accepts_a_bad_one() {
    assert!(
        cors_layer(&[]).is_none(),
        "production is same-origin; an always-on CORS layer would undercut the \
             Sec-Fetch-Site half of the CSRF posture",
    );
    assert!(cors_layer(&["http://localhost:5173".to_string()]).is_some());
    assert!(
        cors_layer(&["not a header value\n".to_string()]).is_none(),
        "an unusable origin must leave CORS off rather than open",
    );
}

#[test]
fn every_security_header_constant_is_a_usable_header_value() {
    for value in [
        config::API_CACHE_CONTROL,
        config::CONTENT_SECURITY_POLICY,
        config::X_FRAME_OPTIONS,
        config::X_CONTENT_TYPE_OPTIONS,
        config::REFERRER_POLICY,
    ] {
        assert!(
            static_header(value).is_some(),
            "{value:?} must survive HeaderValue::from_str",
        );
    }
    assert!(
        config::CONTENT_SECURITY_POLICY.contains("frame-ancestors 'none'"),
        "the CSP must forbid embedding: {}",
        config::CONTENT_SECURITY_POLICY,
    );
}
