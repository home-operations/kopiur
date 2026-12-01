//! Where routes are mounted: the timeout split, the retention-plan route and the repository-kind vocabulary.

use super::*;

// --- the timeout split ------------------------------------------------------

/// `…/file` must be mounted and must not be behind the request timeout, which is
/// why it lives in its own router. A merge that dropped it would turn every
/// download into a 404 — indistinguishable, from the SPA's side, from a stale
/// bundle.
#[tokio::test]
async fn the_download_route_is_mounted_outside_the_timeout() {
    let answer = send(
        as_alice("GET", "/api/v1/snapshots/media/nightly-1/file?path=a.txt")
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_ne!(
        answer.status,
        StatusCode::NOT_FOUND,
        "…/file must be reachable; here it fails for want of a cluster, not a route",
    );
    assert_ne!(
        answer.status,
        StatusCode::METHOD_NOT_ALLOWED,
        "GET is the method it serves",
    );
}

/// `…/file` lives in its own un-timed router, merged separately, so its identity
/// coverage depends on an ordering a refactor could plausibly invert — merge the
/// untimed half *after* the identity layer (as it is merged after the timeout)
/// and the download silently loses it. `CurrentIdentity` then answers 500
/// `identity-missing` rather than failing to compile, and the header stack would
/// still decorate that 500, so nothing else here would notice.
#[tokio::test]
async fn an_anonymous_download_is_a_401_not_a_wiring_bug() {
    let answer = send(
        anonymous("GET", "/api/v1/snapshots/media/nightly-1/file?path=a.txt")
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    let problem = answer.problem();
    assert_eq!(
        problem.r#type, "urn:kopiur:problem:proxy-secret",
        "…/file must sit behind identity_middleware like every other API route",
    );
    assert_ne!(
        problem.r#type, "urn:kopiur:problem:identity-missing",
        "a 500 here would mean the route escaped the identity layer entirely",
    );
}

#[tokio::test]
async fn head_on_the_download_route_is_refused_with_an_allow_header() {
    let answer = send(
        as_alice("HEAD", "/api/v1/snapshots/media/nightly-1/file?path=a.txt")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        answer.header(axum::http::header::ALLOW),
        Some("GET"),
        "a 405 must name the method that would have worked",
    );
}

/// The retention plan is a third route under `/snapshots/{ns}/{name}` — beside
/// the API's own `GET` and the actions router's `DELETE`, and beside browse's
/// absolutely-registered `…/tree` and `…/session`. All five live in one matchit
/// tree, so "it is mounted and it resolves" is a wiring fact worth asserting:
/// a collision here would be a 404 or a 405, not a compile error.
#[tokio::test]
async fn the_retention_plan_route_is_mounted_beside_the_snapshot_detail() {
    let answer = send(
        as_alice("GET", "/api/v1/snapshots/media/nightly-1/retention")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_ne!(
        answer.status,
        StatusCode::NOT_FOUND,
        "…/retention must be reachable; here it fails for want of a cluster, not a route",
    );
    assert_ne!(
        answer.status,
        StatusCode::METHOD_NOT_ALLOWED,
        "GET is the method it serves",
    );
    assert_eq!(
        answer.header(CACHE_CONTROL),
        Some(config::API_CACHE_CONTROL),
        "a new route inherits the shared API layers, not just the router it was added to",
    );
}

#[tokio::test]
async fn the_retention_plan_route_needs_an_identity_like_every_other_read() {
    let answer = send(
        anonymous("GET", "/api/v1/snapshots/media/nightly-1/retention")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.problem().r#type, "urn:kopiur:problem:proxy-secret");
}

// --- one repository-kind vocabulary -----------------------------------------

/// `GET /repositories/{kind}/{name}` and `DELETE …/{kind}/{name}/session` are
/// the same segment in the same URL shape, and they used to disagree about it:
/// the read route took kebab `cluster-repository` case-sensitively, the session
/// route took `clusterrepository` and rejected the hyphen. One parser now backs
/// both, so every spelling must get past parsing on BOTH routes.
///
/// "Got past parsing" is asserted as *not* a 400 `invalid-path`/`invalid` and
/// not a 404: with no cluster to reach, a resolved segment fails deeper for want
/// of an apiserver, which is exactly the proof the routing and parsing worked.
#[tokio::test]
async fn both_repository_kind_routes_accept_the_same_spellings() {
    for spelling in [
        "repository",
        "Repository",
        "cluster-repository",
        "clusterrepository",
        "ClusterRepository",
    ] {
        let read = send(
            as_alice(
                "GET",
                &format!("/api/v1/repositories/{spelling}/nas?namespace=media"),
            )
            .body(Body::empty())
            .expect("request"),
        )
        .await;
        assert_ne!(read.status, StatusCode::NOT_FOUND, "GET {spelling}");
        assert_ne!(
            read.problem().r#type,
            "urn:kopiur:problem:invalid-path",
            "GET {spelling} must be a kind the read route reads",
        );

        let session = send(
            as_alice(
                "DELETE",
                // Both namespaces named, so the one refusal that is about the
                // URL rather than the kind — a ClusterRepository session with
                // no `sessionNamespace` — cannot mask the assertion.
                &format!(
                    "/api/v1/repositories/{spelling}/nas/session\
                     ?namespace=media&sessionNamespace=media"
                ),
            )
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .expect("request"),
        )
        .await;
        assert_ne!(session.status, StatusCode::NOT_FOUND, "DELETE {spelling}");
        assert_ne!(
            session.problem().r#type,
            "urn:kopiur:problem:invalid",
            "DELETE {spelling} must be a kind the session route reads",
        );
    }
}
