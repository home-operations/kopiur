//! Routing behind the CSRF guard, and request-body parsing: ApiJson rejections and the length limit.

use super::*;

// --- routing + the guard ------------------------------------------------

#[tokio::test]
async fn every_mutating_route_exists_and_sits_behind_the_csrf_guard() {
    // Without the SPA's marker header a mutation is refused before any
    // handler runs; with it, the route is matched (and then stops at the
    // identity extractor, which this bare router has no middleware for).
    let routes = [
        ("POST", "/actions/snapshot-now", "{}"),
        ("POST", "/actions/restore", "{}"),
        ("POST", "/actions/suspend", "{}"),
        ("POST", "/actions/maintenance-run", "{}"),
        ("POST", "/actions/replication-run", "{}"),
        ("POST", "/actions/scan-catalog", "{}"),
        ("DELETE", "/snapshots/prod/nightly-1", ""),
    ];

    for (method, uri, body) in routes {
        let mut unguarded = HttpRequest::builder().method(method).uri(uri);
        if !body.is_empty() {
            unguarded = unguarded.header("content-type", "application/json");
        }
        let response = app()
            .oneshot(unguarded.body(Body::from(body)).expect("request"))
            .await
            .expect("response");
        assert_eq!(
            response.status(),
            Status::FORBIDDEN,
            "{method} {uri} must be gated by the CSRF guard"
        );
        assert_eq!(problem_of(response).await.r#type, "urn:kopiur:problem:csrf");

        let response = app()
            .oneshot(spa_request(method, uri, body))
            .await
            .expect("response");
        assert_ne!(
            response.status(),
            Status::NOT_FOUND,
            "{method} {uri} must be a real route"
        );
        assert_ne!(
            response.status(),
            Status::METHOD_NOT_ALLOWED,
            "{method} {uri} must accept that method"
        );
    }
}

#[tokio::test]
async fn a_safe_method_on_a_mutating_path_is_still_not_a_route() {
    // The guard lets safe methods through untouched, so this proves the 405
    // comes from the router rather than from the guard swallowing it.
    let response = app()
        .oneshot(
            HttpRequest::builder()
                .uri("/actions/snapshot-now")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), Status::METHOD_NOT_ALLOWED);
}

// --- ApiJson ------------------------------------------------------------

/// Drive `ApiJson` through a real route so the rejection path is the one
/// axum actually takes.
async fn reject(body: &str) -> Problem {
    let response = app()
        .oneshot(spa_request("POST", "/actions/suspend", body))
        .await
        .expect("response");
    assert_eq!(response.status(), Status::BAD_REQUEST, "body: {body}");
    problem_of(response).await
}

#[tokio::test]
async fn an_unknown_field_is_a_400_naming_the_field() {
    let problem =
        reject(r#"{"kind":"policy","name":"nightly","namespace":"prod","suspend":true,"typo":1}"#)
            .await;

    assert_eq!(problem.r#type, "urn:kopiur:problem:invalid-body");
    assert_eq!(problem.status, 400);
    assert!(
        problem.what.contains("typo"),
        "serde names the offending field and the message must carry it: {}",
        problem.what
    );
    assert_eq!(problem.instance.as_deref(), Some("/actions/suspend"));
    assert!(!problem.fix.is_empty(), "every problem carries a fix");
}

#[tokio::test]
async fn a_wrong_type_is_a_400_naming_the_field() {
    let problem =
        reject(r#"{"kind":"policy","name":"nightly","namespace":"prod","suspend":"yes"}"#).await;

    assert_eq!(problem.r#type, "urn:kopiur:problem:invalid-body");
    assert!(
        problem.what.contains("suspend"),
        "the message must say which field had the wrong type: {}",
        problem.what
    );
}

#[tokio::test]
async fn a_missing_required_field_and_malformed_json_are_both_400s() {
    for body in [r#"{"kind":"policy"}"#, "{not json"] {
        let problem = reject(body).await;
        assert_eq!(problem.r#type, "urn:kopiur:problem:invalid-body");
        assert_eq!(problem.status, 400);
    }
}

// --- oversized bodies ---------------------------------------------------

#[tokio::test]
async fn a_body_over_the_length_limit_is_a_413_not_a_malformed_request() {
    // axum's default request-body limit is 2 MiB. Answering "malformed"
    // here would send the caller hunting for a typo that is not there.
    let oversized = format!(
        r#"{{"kind":"policy","name":"nightly","namespace":"prod","suspend":true,"pad":"{}"}}"#,
        "x".repeat(3 * 1024 * 1024)
    );
    let response = app()
        .oneshot(spa_request("POST", "/actions/suspend", &oversized))
        .await
        .expect("response");

    assert_eq!(response.status(), Status::PAYLOAD_TOO_LARGE);
    let problem = problem_of(response).await;
    assert_eq!(problem.r#type, "urn:kopiur:problem:body-too-large");
    assert_eq!(problem.status, 413);
    assert!(!problem.fix.is_empty(), "413s carry a remediation too");
    assert_eq!(problem.instance.as_deref(), Some("/actions/suspend"));
}

#[test]
fn a_missing_policy_renders_as_the_same_404_the_apiserver_would_have_sent() {
    let error = ApiError::from(not_found(
        "SnapshotPolicy",
        "snapshotpolicies",
        "prod",
        "nightly",
    ));
    assert_eq!(error.status(), Status::NOT_FOUND);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:not-found");
    assert!(error.0.what.contains("nightly"), "{}", error.0.what);
}

// --- the caller's client ------------------------------------------------

#[tokio::test]
async fn action_client_build_failure_uses_client_build_problem() {
    // A caller whose user name cannot be an impersonation header: actions build
    // their context through `api::ops_ctx_in`, so they report the same
    // `client-build` problem (and the same "it's a bug" fix) as every other
    // console request — never a "retry" for a deterministic failure.
    let identity = crate::auth::identity::Identity {
        user: "alice\nbob".to_string(),
        groups: Vec::new(),
        dropped_groups: Vec::new(),
        email: None,
        extra: std::collections::BTreeMap::new(),
        source: kopiur_ui_model::identity::IdentitySource::TrustedHeaders,
    };
    let err = match ops_ctx_in(&test_state(), &identity, "prod") {
        Ok(_) => panic!("an invalid identity must not build a client"),
        Err(e) => e,
    };
    assert_eq!(err.0.status, 500);
    assert_eq!(err.0.r#type, "urn:kopiur:problem:client-build");
    assert!(
        err.0.fix.contains("this is a bug in kopiur-ui"),
        "{}",
        err.0.fix
    );
}
