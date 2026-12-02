use super::*;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{StatusCode, header};

use crate::AppState;
use crate::config::UiConfig;

use std::sync::Arc;

use axum::http::Request;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

use crate::auth::csrf::{REQUEST_HEADER, REQUEST_HEADER_VALUE, SEC_FETCH_SITE};
use crate::auth::{AuthState, identity_middleware};
use crate::config::*;
use kopiur_ui_model::problem::Problem;

const SESSION: &str = "/api/v1/snapshots/media/nightly-1/session";
const TREE: &str = "/api/v1/snapshots/media/nightly-1/tree";
const FILE: &str = "/api/v1/snapshots/media/nightly-1/file";

/// The browse routers — BOTH of them — with the identity middleware in
/// front, running as a fixed anonymous user whose kube client points at a
/// closed port, so any handler that DID reach the cluster fails loudly
/// rather than passing.
///
/// `router().merge(router_untimed())` is how [`crate::app`] assembles them
/// too, minus the timeout that is the only reason they are two. Merging them
/// here is what keeps these tests honest about the surface a browser sees:
/// with only `router()`, every `…/file` assertion below would pass by
/// 404ing.
///
/// A real [`AuthState::new`], never `AuthState::unconfigured()`: the
/// unconfigured placeholder is fail-closed and 500s every request, which
/// would mask every refusal these tests exist to assert.
fn app() -> Router {
    let cfg = config();
    let state = AppState {
        metrics: Arc::new(crate::metrics::UiMetrics::new(Arc::new(
            kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"),
        ))),
        readiness: Arc::new(crate::ops_listener::Readiness::new(
            crate::static_files::is_placeholder(),
        )),
        auth: Arc::new(AuthState::new(
            cfg.auth.clone(),
            kube::Config::new(
                "http://127.0.0.1:1/"
                    .parse()
                    .expect("a literal URL parses as a Uri"),
            ),
            cfg.client_cache.clone(),
        )),
        source: Arc::new(crate::cache::Source::Impersonated),
        sessions: Arc::new(session_pool::SessionPool::default()),
        cfg: Arc::new(cfg),
    };
    router()
        .merge(router_untimed())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            identity_middleware,
        ))
        .with_state(state)
}

fn config() -> UiConfig {
    UiConfig {
        addr: DEFAULT_ADDR.parse().expect("default addr"),
        ops_addr: DEFAULT_OPS_ADDR.parse().expect("default ops addr"),
        auth: AuthConfig {
            mode: AuthMode::AnonymousOnly(AnonymousIdentity {
                user: "viewer".to_string(),
                groups: Vec::new(),
            }),
            groups_separator: DEFAULT_GROUPS_SEPARATOR.to_string(),
            groups_format: crate::config::GroupsFormat::Delimited,
            email_header: None,
            extra_keys: Vec::new(),
            allowed_groups: None,
            proxy_secret: None,
        },
        operator_namespace: Some("kopiur-system".to_string()),
        mover_image: None,
        mover_image_pull_secrets: Vec::new(),
        cache_enabled: false,
        session: SessionLimits {
            ttl: Duration::from_secs(900),
            ready_timeout: Duration::from_secs(300),
            max_starts: DEFAULT_MAX_SESSION_STARTS,
            max_exec_per_identity: DEFAULT_MAX_EXEC_PER_IDENTITY,
            max_exec_global: DEFAULT_MAX_EXEC_GLOBAL,
        },
        download_max_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
        download_chunk_timeout: Duration::from_secs(60),
        manifest_max_bytes: DEFAULT_MAX_MANIFEST_BYTES,
        snapshot_list_cap: DEFAULT_SNAPSHOT_LIST_CAP,
        client_cache: CacheLimits {
            size: DEFAULT_CLIENT_CACHE_SIZE,
            ttl: Duration::from_secs(600),
        },
        sar_ttl: Duration::from_secs(60),
        sar_cache_size: DEFAULT_SAR_CACHE_SIZE,
        tls: None,
        cors_origins: Vec::new(),
    }
}

async fn send(request: Request<Body>) -> (StatusCode, Option<Problem>) {
    let (status, _, problem) = send_full(request).await;
    (status, problem)
}

/// [`send`] keeping the response headers.
///
/// The two-tuple form drops them, which is fine for the refusals most of
/// these tests assert — but a 405 whose whole contract is the `Allow` header
/// it carries cannot be checked through it, and a header nobody asserts is a
/// header that quietly disappears.
async fn send_full(request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Option<Problem>) {
    let response = app().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, headers, serde_json::from_slice(&bytes).ok())
}

fn request(method: &str, uri: &str) -> axum::http::request::Builder {
    Request::builder().method(method).uri(uri)
}

/// The `type` URN of a problem body, or the empty string when the response
/// was not one.
fn kind(problem: Option<Problem>) -> String {
    problem.map(|p| p.r#type).unwrap_or_default()
}

#[tokio::test]
async fn every_browse_route_is_mounted_with_exactly_its_documented_methods() {
    // A mounted path answers its own methods and 405s the rest; an unmounted
    // one 404s. That difference is what distinguishes "wired" from "typo'd".
    //
    // The marker header is sent because `route_layer` runs on a matched
    // PATH — a mutating method the router does not serve is refused by the
    // CSRF gate before the method router ever sees it, which is a correct
    // answer but not the one under test here.
    for (method, uri) in [
        ("PUT", SESSION),
        ("PATCH", SESSION),
        ("POST", TREE),
        ("DELETE", TREE),
        ("POST", FILE),
        ("PUT", "/api/v1/repositories/Repository/nas/session"),
        ("POST", "/api/v1/repositories/Repository/nas/session"),
    ] {
        let (status, _) = send(
            request(method, uri)
                .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {uri} must be a 405 on a mounted path"
        );
    }

    for uri in [
        "/api/v1/snapshots/media/nightly-1/nope",
        "/api/v1/snapshots/media/session",
        "/api/v1/repositories/Repository/media/nas/session",
    ] {
        let (status, _) = send(request("GET", uri).body(Body::empty()).expect("req")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri} is not a browse route");
    }
}

#[tokio::test]
async fn head_on_the_download_route_is_refused_and_says_what_is_allowed() {
    // A 405 whose entire contract is its `Allow` header: without one the
    // answer is unactionable, and RFC 9110 requires it. The header is the
    // reason `…/file` is `get(..).head(head_not_allowed)` rather than a bare
    // `get(..)` — axum would otherwise serve HEAD by running `download` and
    // discarding the body, spending two pod execs and an exec permit to
    // produce a `Content-Length` the caller already has.
    let (status, headers, _) = send_full(
        request("HEAD", &format!("{FILE}?path=a.txt"))
            .body(Body::empty())
            .expect("req"),
    )
    .await;

    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        headers
            .get(header::ALLOW)
            .map(|v| v.to_str().expect("Allow is ASCII")),
        Some("GET"),
        "a 405 must name the methods that would have worked",
    );
}

/// The two routers together are the browse surface, and `…/file` is only in
/// the second one. A merge that dropped it would turn every download into a
/// 404 — and, because the timeout split is the only reason for the second
/// router, that is exactly the mistake a future refactor makes.
#[tokio::test]
async fn the_download_route_is_only_reachable_because_the_untimed_router_is_merged() {
    let only_timed = router();
    assert!(
        format!("{only_timed:?}").contains("/tree"),
        "sanity: the timed router still carries the other browse routes",
    );

    let (status, _) = send(
        request("GET", &format!("{FILE}?path=a.txt"))
            .header(SEC_FETCH_SITE, "same-origin")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::NOT_FOUND,
        "…/file must be mounted; it fails for want of a cluster, not for want of a route",
    );
}

#[tokio::test]
async fn starting_and_ending_a_session_is_behind_the_csrf_gate() {
    for method in ["POST", "DELETE"] {
        let (status, problem) =
            send(request(method, SESSION).body(Body::empty()).expect("req")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {SESSION}");
        assert_eq!(
            kind(problem),
            "urn:kopiur:problem:csrf",
            "{method} must be refused without the SPA's marker header"
        );
    }

    let (status, problem) = send(
        request(
            "DELETE",
            "/api/v1/repositories/Repository/nas/session?namespace=media",
        )
        .body(Body::empty())
        .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(kind(problem), "urn:kopiur:problem:csrf");
}

#[tokio::test]
async fn reading_is_not_behind_the_csrf_gate() {
    // The reads must stay reachable without the marker header: `GET …/file`
    // is a browser navigation that cannot carry one. Whatever these fail
    // with (they cannot reach a cluster here), it must not be the CSRF
    // refusal — that would make downloads impossible.
    for uri in [SESSION, TREE, FILE] {
        let (_status, problem) = send(request("GET", uri).body(Body::empty()).expect("req")).await;
        assert_ne!(kind(problem), "urn:kopiur:problem:csrf", "GET {uri}");
    }
}

#[tokio::test]
async fn a_download_from_another_site_is_refused_before_the_cluster_is_touched() {
    let (status, problem) = send(
        request("GET", &format!("{FILE}?path=a.txt"))
            .header(SEC_FETCH_SITE, "cross-site")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let problem = problem.expect("problem+json");
    assert_eq!(problem.r#type, "urn:kopiur:problem:csrf");
    assert!(problem.detail.contains("cross-site"), "{}", problem.detail);

    // `same-origin` (the SPA's own link) and `none` (a typed URL) get past
    // the gate — they then fail on the unreachable cluster, not here.
    for site in ["same-origin", "none"] {
        let (_status, problem) = send(
            request("GET", &format!("{FILE}?path=a.txt"))
                .header(SEC_FETCH_SITE, site)
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_ne!(
            kind(problem),
            "urn:kopiur:problem:csrf",
            "Sec-Fetch-Site: {site}"
        );
    }
}

#[tokio::test]
async fn a_path_that_escapes_the_snapshot_is_refused_before_the_cluster_is_touched() {
    for (uri, path) in [(TREE, "/etc/passwd"), (TREE, "a/../../b"), (FILE, "..")] {
        let (status, problem) = send(
            request("GET", &format!("{uri}?path={}", urlencode(path)))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}?path={path}");
        assert_eq!(kind(problem), "urn:kopiur:problem:invalid");
    }
}

#[tokio::test]
async fn a_mistyped_query_parameter_is_refused_rather_than_ignored() {
    // `?limits=1` silently answered with the default page size is the kind
    // of bug a user never reports and never works around.
    for uri in [format!("{TREE}?limits=1"), format!("{FILE}?paths=a.txt")] {
        let (status, problem) = send(request("GET", &uri).body(Body::empty()).expect("req")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        // problem+json, not axum's plain-text rejection — the SPA parses
        // every error body as a Problem.
        assert_eq!(kind(problem), "urn:kopiur:problem:invalid", "{uri}");
    }
}

#[tokio::test]
async fn a_cross_site_download_is_refused_before_its_query_is_even_parsed() {
    // Ordering, asserted rather than assumed: a cross-site request with a
    // malformed query must be told it is cross-site, not told about its
    // parameters. The 403 is also what a security review reads first.
    let (status, problem) = send(
        request("GET", &format!("{FILE}?paths=a.txt&nonsense=1"))
            .header(SEC_FETCH_SITE, "cross-site")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(kind(problem), "urn:kopiur:problem:csrf");
}

#[tokio::test]
async fn head_on_a_file_is_refused_rather_than_served_expensively() {
    // axum's `get()` would otherwise serve HEAD by running the whole
    // handler — two pod execs and an exec permit — and then dropping the
    // body, which also books a bogus incomplete-download count.
    let (status, _) = send(
        request("HEAD", &format!("{FILE}?path=a.txt"))
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    // The other reads keep the ordinary GET/HEAD behaviour: they are cheap
    // and answer from Job metadata.
    for uri in [SESSION, TREE] {
        let (status, _) = send(request("HEAD", uri).body(Body::empty()).expect("req")).await;
        assert_ne!(
            status,
            StatusCode::METHOD_NOT_ALLOWED,
            "HEAD {uri} is served like its GET"
        );
    }
}

#[tokio::test]
async fn a_session_body_that_is_not_the_documented_shape_is_a_400() {
    let (status, problem) = send(
        request("POST", SESSION)
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"ttl_seconds": 300}"#))
            .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(kind(problem), "urn:kopiur:problem:invalid");
}

#[tokio::test]
async fn ending_a_repository_session_needs_enough_to_find_it() {
    // Past the CSRF gate, but naming a namespaced Repository with no
    // namespace: refused before any lookup, because there is nothing to
    // look up.
    let (status, problem) = send(
        request("DELETE", "/api/v1/repositories/Repository/nas/session")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let problem = problem.expect("problem+json");
    assert!(problem.fix.contains("namespace="), "{}", problem.fix);

    // A ClusterRepository has no namespace of its own, so the session's
    // must be named.
    let (status, problem) = send(
        request(
            "DELETE",
            "/api/v1/repositories/ClusterRepository/nas/session",
        )
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .body(Body::empty())
        .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let problem = problem.expect("problem+json");
    assert!(problem.fix.contains("sessionNamespace="), "{}", problem.fix);

    // An unknown kind never becomes a lookup either.
    let (status, _) = send(
        request(
            "DELETE",
            "/api/v1/repositories/Secret/nas/session?namespace=media",
        )
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .body(Body::empty())
        .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// Minimal percent-encoding for the test URIs above.
fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}
