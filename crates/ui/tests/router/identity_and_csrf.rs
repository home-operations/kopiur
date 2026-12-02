//! The identity layer and the CSRF guard, as the whole app applies them.

use super::*;

// --- identity ---------------------------------------------------------------

#[tokio::test]
async fn a_request_with_no_identity_is_a_401_challenging_the_proxy() {
    let answer = send(
        anonymous("GET", "/api/v1/gates")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        answer.header(WWW_AUTHENTICATE),
        Some("Kopiur-Proxy"),
        "a browser must not be shown a credential dialog it can never satisfy, so the \
         challenge names the trust boundary rather than an HTTP auth scheme",
    );
    let problem = answer.problem();
    assert_eq!(problem.r#type, "urn:kopiur:problem:proxy-secret");
    assert_eq!(problem.instance.as_deref(), Some("/api/v1/gates"));
}

#[tokio::test]
async fn the_proxy_secret_is_checked_before_the_identity_headers_are_believed() {
    let answer = send(
        anonymous("GET", "/api/v1/gates")
            .header(USER_HEADER, "alice")
            .header(PROXY_TOKEN_HEADER, "wrong")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        answer.problem().r#type,
        "urn:kopiur:problem:proxy-secret",
        "in a cluster anything that can reach the Service can set the identity headers, so \
         they are only meaningful once the token has been checked",
    );
}

#[tokio::test]
async fn a_forbidden_principal_is_refused_before_any_handler_runs() {
    let answer = send(
        anonymous("GET", "/api/v1/gates")
            .header(USER_HEADER, "system:admin")
            .header(PROXY_TOKEN_HEADER, PROXY_SECRET)
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(
        answer.problem().r#type,
        "urn:kopiur:problem:forbidden-principal",
        "a proxy must never be able to make the UI impersonate a system: principal",
    );
}

/// The browse routes register ABSOLUTE paths and are therefore `merge`d at the
/// root, not nested — and a merged router inherits nothing from a nest point. If
/// the identity layer were applied to the nest point only, this request would
/// reach a handler and 500 on `CurrentIdentity` instead of 401ing.
#[tokio::test]
async fn a_browse_route_sits_behind_the_identity_layer_too() {
    let answer = send(
        anonymous("GET", "/api/v1/snapshots/media/nightly-1/tree")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.problem().r#type, "urn:kopiur:problem:proxy-secret");
    assert_eq!(
        answer.header(CACHE_CONTROL),
        Some(config::API_CACHE_CONTROL),
        "the security headers must reach the merged whole, not just the nest point",
    );
}

// --- CSRF -------------------------------------------------------------------

#[tokio::test]
async fn a_mutation_without_the_spa_marker_header_is_refused() {
    let answer = send(
        as_alice("POST", "/api/v1/actions/suspend")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.problem().r#type, "urn:kopiur:problem:csrf");
    assert_eq!(
        answer.problem().instance.as_deref(),
        Some("/api/v1/actions/suspend")
    );
}

#[tokio::test]
async fn a_mutation_from_another_site_is_refused_even_with_the_marker_header() {
    let answer = send(
        as_alice("POST", "/api/v1/actions/suspend")
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header("sec-fetch-site", "cross-site")
            .body(Body::from("{}"))
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.problem().r#type, "urn:kopiur:problem:csrf");
}
