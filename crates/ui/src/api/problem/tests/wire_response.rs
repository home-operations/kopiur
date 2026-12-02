//! The wire response: problem+json headers, the 401 challenge, optional members, and the one-pointer payload.

use super::*;

/// The boxing is what lets the whole crate compile clean under
/// `clippy::result_large_err` with no `allow` anywhere. If someone unboxes
/// the payload, `-D warnings` starts failing in thirteen modules at once and
/// the tempting fix is another blanket `allow`; this test names the real
/// remedy instead. `size_of::<ApiError>()` is one pointer.
#[test]
fn the_problem_payload_is_boxed_so_no_module_needs_a_large_err_allow() {
    assert_eq!(
        std::mem::size_of::<ApiError>(),
        std::mem::size_of::<*const Problem>(),
        "ApiError must be one pointer wide; a `Result<T, ApiError>` is on the success \
             path of every handler in this crate",
    );
    for source in [
        include_str!("../../mod.rs"),
        include_str!("../../extract.rs"),
        include_str!("../../paging.rs"),
        include_str!("../../views.rs"),
        include_str!("../../tests.rs"),
        include_str!("../../extractor_rejection_tests.rs"),
        include_str!("../../../actions/mod.rs"),
        include_str!("../../../actions/extract.rs"),
        include_str!("../../../actions/handlers.rs"),
        include_str!("../../../actions/receipts.rs"),
        include_str!("../../../actions/restore_mapping.rs"),
        include_str!("../../../actions/targets.rs"),
        include_str!("../../../actions/tests/mod.rs"),
        include_str!("../../../actions/tests/kind_tables.rs"),
        include_str!("../../../actions/tests/namespaces_and_targets.rs"),
        include_str!("../../../actions/tests/receipts.rs"),
        include_str!("../../../actions/tests/restore_mapping.rs"),
        include_str!("../../../actions/tests/routing_and_bodies.rs"),
        include_str!("../../../browse/mod.rs"),
        include_str!("../../../browse/capped.rs"),
        include_str!("../../../browse/contents.rs"),
        include_str!("../../../browse/live.rs"),
        include_str!("../../../browse/problems.rs"),
        include_str!("../../../browse/sessions.rs"),
        include_str!("../../../browse/router_tests.rs"),
        include_str!("../../../browse/tests/mod.rs"),
        include_str!("../../../browse/tests/downloads.rs"),
        include_str!("../../../browse/tests/listing.rs"),
        include_str!("../../../browse/tests/requests_and_problems.rs"),
        include_str!("../../../lib.rs"),
        include_str!("../../../tests/mod.rs"),
        include_str!("../../../tests/downloads.rs"),
        include_str!("../../../tests/spa_and_headers.rs"),
        include_str!("../../../tests/timeouts.rs"),
    ] {
        let offending: Vec<&str> = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| line.contains("allow(clippy::result_large_err"))
            .collect();
        assert!(
            offending.is_empty(),
            "box the Problem instead of allowing the lint: {offending:?}",
        );
    }
}

// --- the wire response --------------------------------------------------

#[tokio::test]
async fn the_response_is_problem_json_and_never_cached() {
    let (status, headers, body) = parse(ApiError::from(sample(OpsErrorKind::NotFound))).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "application/problem+json"
    );
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(
        headers.get(header::WWW_AUTHENTICATE).is_none(),
        "only a 401 challenges"
    );
    assert_eq!(body.status, 404);
    assert_eq!(body.title, "Not found");
}

#[tokio::test]
async fn a_401_challenges_with_the_proxy_scheme() {
    let (status, headers, body) = parse(ApiError::from(AuthError::ProxySecretMissing)).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers.get(header::WWW_AUTHENTICATE).unwrap(),
        PROXY_CHALLENGE
    );
    assert_eq!(body.status, 401);
}

#[test]
fn the_builders_populate_the_optional_members() {
    let api = problem(400, "invalid", "What.", "Why.", "fix it")
        .with_instance("/api/v1/snapshots")
        .with_kube_reason("Invalid");

    assert_eq!(api.0.detail, "What. Why.");
    assert_eq!(api.0.title, "Invalid");
    assert_eq!(api.0.instance.as_deref(), Some("/api/v1/snapshots"));
    assert_eq!(api.0.kube_reason.as_deref(), Some("Invalid"));
}
