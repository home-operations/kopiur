use super::*;

use crate::AppState;
use crate::config::UiConfig;

use axum::body::Body;
use axum::http::{Request, StatusCode, header::CONTENT_TYPE};
use http_body_util::BodyExt as _;
use std::sync::Arc;
use tower::ServiceExt as _;

fn anonymous_auth_config() -> crate::config::AuthConfig {
    use crate::config::*;
    AuthConfig {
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
    }
}

fn test_config() -> UiConfig {
    use crate::config::*;
    UiConfig {
        addr: DEFAULT_ADDR.parse().unwrap(),
        ops_addr: DEFAULT_OPS_ADDR.parse().unwrap(),
        auth: anonymous_auth_config(),
        operator_namespace: None,
        mover_image: None,
        mover_image_pull_secrets: Vec::new(),
        cache_enabled: false,
        session: SessionLimits {
            ttl: std::time::Duration::from_secs(900),
            ready_timeout: std::time::Duration::from_secs(300),
            max_starts: DEFAULT_MAX_SESSION_STARTS,
            max_exec_per_identity: DEFAULT_MAX_EXEC_PER_IDENTITY,
            max_exec_global: DEFAULT_MAX_EXEC_GLOBAL,
        },
        download_max_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
        manifest_max_bytes: DEFAULT_MAX_MANIFEST_BYTES,
        download_chunk_timeout: std::time::Duration::from_secs(60),
        snapshot_list_cap: DEFAULT_SNAPSHOT_LIST_CAP,
        client_cache: CacheLimits {
            size: DEFAULT_CLIENT_CACHE_SIZE,
            ttl: std::time::Duration::from_secs(600),
        },
        sar_ttl: std::time::Duration::from_secs(60),
        sar_cache_size: DEFAULT_SAR_CACHE_SIZE,
        tls: None,
        cors_origins: Vec::new(),
    }
}

/// An `AppState` whose auth is WIRED — `AuthState::unconfigured()` fails
/// closed and 500s every request, which would mask the 400 under test — and
/// whose anonymous identity resolves with no headers at all.
fn wired_state() -> AppState {
    // Points at nothing: these requests must fail at the extractor, long before
    // anything would dial a cluster.
    wired_state_at("http://127.0.0.1:1/")
}

/// [`wired_state`] talking to the API server at `url`.
pub(super) fn wired_state_at(url: &str) -> AppState {
    let provider = Arc::new(kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"));
    AppState {
        cfg: Arc::new(test_config()),
        metrics: Arc::new(crate::metrics::UiMetrics::new(provider)),
        readiness: Arc::new(crate::ops_listener::Readiness::new(
            crate::static_files::is_placeholder(),
        )),
        auth: Arc::new(crate::auth::AuthState::new(
            anonymous_auth_config(),
            kube::Config::new(url.parse().expect("a literal URL")),
            crate::config::CacheLimits {
                size: 1,
                ttl: std::time::Duration::from_secs(60),
            },
        )),
        source: Arc::new(crate::cache::Source::Impersonated),
        sessions: Arc::new(crate::browse::session_pool::SessionPool::default()),
    }
}

/// `GET uri` through the identity middleware and the read API.
async fn get(uri: &str) -> (StatusCode, Option<String>, serde_json::Value) {
    get_from(wired_state(), uri).await
}

/// `GET uri` against `state`.
pub(super) async fn get_from(
    state: AppState,
    uri: &str,
) -> (StatusCode, Option<String>, serde_json::Value) {
    let app = router()
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::identity_middleware,
        ))
        .with_state(state);
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, content_type, body)
}

#[tokio::test]
async fn a_missing_required_query_parameter_is_a_problem_document() {
    // `/events` needs all three; omitting `kind` is an axum QueryRejection,
    // which used to escape as two words of `text/plain`.
    let (status, content_type, body) = get("/events?namespace=media&name=nightly-1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        content_type.as_deref(),
        Some("application/problem+json"),
        "the SPA switches on the content type to decide whether a body is an error"
    );
    assert_eq!(body["type"], "urn:kopiur:problem:invalid-query");
    assert_eq!(body["status"], 400);
    assert!(
        body["why"].as_str().is_some_and(|w| w.contains("kind")),
        "the rejection names the parameter it wanted: {}",
        body["why"]
    );
    assert!(!body["fix"].as_str().unwrap_or_default().is_empty());
    assert_eq!(body["instance"], "/events");
}

/// One ignored-parameter case per read query type.
///
/// A query parameter that is accepted and silently dropped is worse than one
/// that is refused: the caller reads an unfiltered answer as a filtered one.
/// `?namespace=` on `/doctor` was exactly that — accepted, ignored,
/// cluster-wide anyway — which is why every read query now denies unknown
/// fields.
#[tokio::test]
async fn a_query_parameter_no_endpoint_knows_is_refused_rather_than_ignored() {
    for uri in [
        // NamespaceQuery, on each of the shapes that use it.
        "/repositories?namespce=media",
        "/me?nammespace=media",
        // NoQuery — an endpoint with no parameters still refuses one.
        "/namespaces?namespace=media",
        "/overview?namespce=media",
        // DoctorQuery — the finding that motivated this.
        "/doctor?namesapce=media",
        "/doctor?stuckTreshold=60",
        // SnapshotQuery.
        "/snapshots?repositoryKnd=cluster-repository",
        // EventQuery.
        "/events?namespace=media&kind=Snapshot&name=nightly-1&extra=1",
    ] {
        let (status, content_type, body) = get(uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(
            content_type.as_deref(),
            Some("application/problem+json"),
            "{uri}"
        );
        assert_eq!(body["type"], "urn:kopiur:problem:invalid-query", "{uri}");
    }
}

/// The parameter doctor gained, and the proof it is read rather than
/// tolerated: a well-formed `?namespace=` gets past query parsing into the
/// handler, where it fails for want of a cluster.
#[tokio::test]
async fn the_doctor_namespace_parameter_is_accepted() {
    let (status, _, body) = get("/doctor?namespace=media").await;
    assert_ne!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_ne!(body["type"], "urn:kopiur:problem:invalid-query", "{body}");
}

#[tokio::test]
async fn a_bad_path_segment_is_a_problem_document() {
    // A segment that is not a repository kind at all. (The kind spellings a
    // client could plausibly round-trip — `Repository`,
    // `ClusterRepository`, `clusterrepository` — all resolve now; see
    // `every_accepted_repository_kind_spelling_resolves_to_the_same_kind`.)
    let (status, content_type, body) = get("/repositories/Secret/nas?namespace=media").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(content_type.as_deref(), Some("application/problem+json"));
    assert_eq!(body["type"], "urn:kopiur:problem:invalid-path");
    assert!(
        body["fix"]
            .as_str()
            .is_some_and(|f| f.contains("cluster-repository")),
        "the remedy spells the form that would have worked: {}",
        body["fix"]
    );
}

/// The read route and the browse session-delete route take the same segment
/// out of the same URL shape, so every spelling must resolve on BOTH. A
/// resolved segment means the request got past routing and path parsing into
/// the handler — where it fails for want of a cluster, which is neither a
/// 400 `invalid-path` nor a 404.
#[tokio::test]
async fn every_kind_spelling_resolves_on_the_repository_read_route() {
    for spelling in [
        "repository",
        "Repository",
        "cluster-repository",
        "clusterrepository",
        "ClusterRepository",
    ] {
        let (status, _, body) = get(&format!("/repositories/{spelling}/nas?namespace=media")).await;
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "{spelling} must match the route"
        );
        assert_ne!(
            body["type"], "urn:kopiur:problem:invalid-path",
            "{spelling} must be a kind this route reads, got {body}"
        );
    }
}

#[tokio::test]
async fn a_non_numeric_pagination_parameter_is_a_problem_document() {
    let (status, content_type, body) = get("/snapshots?limit=lots").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(content_type.as_deref(), Some("application/problem+json"));
    assert_eq!(body["type"], "urn:kopiur:problem:invalid-query");
}
