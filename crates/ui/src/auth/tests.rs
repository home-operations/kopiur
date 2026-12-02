use super::*;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Request as HttpRequest, StatusCode};
use axum::routing::{get, post};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

use crate::config::{AnonymousIdentity, DEFAULT_GROUPS_SEPARATOR, UiConfig};
use kopiur_ui_model::problem::Problem;

const USER_HEADER: &str = "x-forwarded-user";
const GROUPS_HEADER: &str = "x-forwarded-groups";

fn header_auth(proxy_secret: Option<&[u8]>) -> AuthConfig {
    AuthConfig {
        mode: AuthMode::Headers {
            user: HeaderName::from_static(USER_HEADER),
            groups: Some(HeaderName::from_static(GROUPS_HEADER)),
            anonymous_fallback: None,
        },
        groups_separator: DEFAULT_GROUPS_SEPARATOR.to_string(),
        groups_format: crate::config::GroupsFormat::Delimited,
        email_header: None,
        extra_keys: Vec::new(),
        allowed_groups: None,
        proxy_secret: proxy_secret.map(<[u8]>::to_vec),
    }
}

fn anonymous_auth() -> AuthConfig {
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

fn state(auth: AuthConfig) -> AppState {
    state_with(auth.clone(), || {
        AuthState::new(
            auth.clone(),
            kube::Config::new("http://127.0.0.1:1/".parse().expect("test url")),
            CacheLimits {
                size: 8,
                ttl: Duration::from_secs(600),
            },
        )
    })
}

fn state_with(auth: AuthConfig, build: impl Fn() -> AuthState) -> AppState {
    let provider = Arc::new(kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"));
    let mut cfg = base_config();
    cfg.auth = auth;
    AppState {
        cfg: Arc::new(cfg),
        metrics: Arc::new(crate::metrics::UiMetrics::new(provider)),
        readiness: Arc::new(crate::ops_listener::Readiness::new(
            crate::static_files::is_placeholder(),
        )),
        auth: Arc::new(build()),
        source: Arc::new(crate::cache::Source::Impersonated),
        sessions: Arc::new(crate::browse::session_pool::SessionPool::default()),
    }
}

fn base_config() -> UiConfig {
    use crate::config::*;
    UiConfig {
        addr: DEFAULT_ADDR.parse().expect("default addr"),
        ops_addr: DEFAULT_OPS_ADDR.parse().expect("default ops addr"),
        auth: anonymous_auth(),
        operator_namespace: None,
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
        sar_cache_size: crate::config::DEFAULT_SAR_CACHE_SIZE,
        tls: None,
        cors_origins: Vec::new(),
    }
}

/// A router that echoes back what the middleware resolved, so a test can
/// assert on the identity a handler actually sees.
fn app(auth: AuthConfig) -> Router {
    router(state(auth))
}

/// The same router over the placeholder auth state `main` starts with.
fn unwired_app() -> Router {
    router(state_with(anonymous_auth(), AuthState::unconfigured))
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/whoami", get(whoami))
        .route("/api/v1/write", post(write))
        .layer(axum::middleware::from_fn(mutation_guard))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            identity_middleware,
        ))
        .with_state(state)
}

/// `user|groups|whether a Cookie survived|whether the proxy token survived`.
async fn whoami(CurrentIdentity(id): CurrentIdentity, headers: HeaderMap) -> String {
    format!(
        "{}|{}|{}|{}",
        id.user,
        id.groups.join(","),
        headers.contains_key("cookie"),
        headers.contains_key(proxy_secret::PROXY_TOKEN_HEADER)
    )
}

async fn write() -> &'static str {
    "written"
}

fn get_request(pairs: &[(&str, &str)]) -> HttpRequest<Body> {
    let mut builder = HttpRequest::builder().uri("/api/v1/whoami");
    for (name, value) in pairs {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::empty()).expect("test request")
}

async fn body_text(response: Response) -> String {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf-8 body")
}

async fn body_problem(response: Response) -> Problem {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("problem+json")
}

#[tokio::test]
async fn a_request_with_no_identity_is_a_problem_json_401() {
    let response = app(header_auth(None))
        .oneshot(get_request(&[]))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::WWW_AUTHENTICATE)
            .unwrap(),
        "Kopiur-Proxy"
    );
    let problem = body_problem(response).await;
    assert_eq!(problem.r#type, "urn:kopiur:problem:no-identity");
    assert_eq!(problem.instance.as_deref(), Some("/api/v1/whoami"));
    assert!(problem.fix.contains(USER_HEADER), "{}", problem.fix);
}

#[tokio::test]
async fn the_proxy_secret_is_checked_before_the_identity_headers_are_believed() {
    let auth = header_auth(Some(b"s3cr3t"));

    for (headers, why) in [
        (vec![(USER_HEADER, "alice")], "no token at all"),
        (
            vec![(USER_HEADER, "alice"), ("x-kopiur-proxy-token", "wrong")],
            "the wrong token",
        ),
    ] {
        let response = app(auth.clone())
            .oneshot(get_request(&headers))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{why}");
        let problem = body_problem(response).await;
        assert_eq!(problem.r#type, "urn:kopiur:problem:proxy-secret", "{why}");
    }

    let response = app(auth)
        .oneshot(get_request(&[
            (USER_HEADER, "alice"),
            ("x-kopiur-proxy-token", "s3cr3t"),
        ]))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_handler_sees_the_resolved_identity_and_no_credentials() {
    let response = app(header_auth(Some(b"s3cr3t")))
        .oneshot(get_request(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, "ops,dev"),
            ("x-kopiur-proxy-token", "s3cr3t"),
            ("cookie", "session=abc"),
            ("authorization", "Bearer nope"),
            ("proxy-authorization", "Basic nope"),
            ("x-forwarded-access-token", "nope"),
            ("x-forwarded-authorization", "nope"),
        ]))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;
    let fields: Vec<&str> = body.split('|').collect();
    assert_eq!(fields[0], "alice");
    assert_eq!(fields[1], "dev,ops,system:authenticated");
    assert_eq!(
        fields[2], "false",
        "the handler must not be able to read a Cookie: {body}"
    );
    assert_eq!(
        fields[3], "false",
        "the proxy shared secret is a credential for the trust boundary and must not \
             survive the check that consumed it: {body}"
    );
}

#[tokio::test]
async fn a_forbidden_principal_is_a_403_before_any_handler_runs() {
    let response = app(header_auth(None))
        .oneshot(get_request(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, "system:masters"),
        ]))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let problem = body_problem(response).await;
    assert_eq!(problem.r#type, "urn:kopiur:problem:forbidden-principal");
}

#[tokio::test]
async fn anonymous_only_mode_needs_neither_headers_nor_a_secret() {
    let response = app(anonymous_auth())
        .oneshot(get_request(&[]))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    assert!(body_text(response).await.starts_with("viewer|"));
}

#[tokio::test]
async fn a_mutation_without_the_marker_header_is_refused() {
    let response = app(anonymous_auth())
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri("/api/v1/write")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .expect("test request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let problem = body_problem(response).await;
    assert_eq!(problem.r#type, "urn:kopiur:problem:csrf");
    assert_eq!(problem.instance.as_deref(), Some("/api/v1/write"));
}

#[tokio::test]
async fn a_mutation_from_the_spa_is_allowed() {
    let response = app(anonymous_auth())
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri("/api/v1/write")
                .header("content-type", "application/json")
                .header(csrf::REQUEST_HEADER, csrf::REQUEST_HEADER_VALUE)
                .header("sec-fetch-site", "same-origin")
                .body(Body::from("{}"))
                .expect("test request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_mutation_with_a_form_body_is_refused_even_with_the_marker_header() {
    let response = app(anonymous_auth())
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri("/api/v1/write")
                .header("content-type", "application/x-www-form-urlencoded")
                .header(csrf::REQUEST_HEADER, csrf::REQUEST_HEADER_VALUE)
                .body(Body::from("a=1"))
                .expect("test request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[test]
fn a_body_is_detected_from_any_of_its_framings() {
    let mut headers = HeaderMap::new();
    assert!(!has_body(&headers), "a bare DELETE carries nothing");

    headers.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
    assert!(!has_body(&headers));
    headers.insert(CONTENT_LENGTH, HeaderValue::from_static("2"));
    assert!(has_body(&headers));

    let mut headers = HeaderMap::new();
    headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
    assert!(has_body(&headers), "a chunked body has no length");

    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain"),
    );
    assert!(
        has_body(&headers),
        "a declared content type is checked even without a length"
    );
}

#[tokio::test]
async fn the_unconfigured_placeholder_refuses_every_request_instead_of_inventing_an_identity() {
    let response = unwired_app()
        .oneshot(get_request(&[(USER_HEADER, "alice")]))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let problem = body_problem(response).await;
    assert_eq!(problem.r#type, "urn:kopiur:problem:not-wired");
    assert!(problem.fix.contains("report it"), "{}", problem.fix);
}

#[tokio::test]
async fn the_unconfigured_placeholder_refuses_an_anonymous_request_too() {
    // The old `Default` served this one as an invented anonymous user.
    let response = unwired_app()
        .oneshot(get_request(&[]))
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body_problem(response).await.r#type,
        "urn:kopiur:problem:not-wired"
    );
}

#[tokio::test]
async fn a_wired_state_is_never_not_wired() {
    assert!(
        AuthState::new(
            anonymous_auth(),
            kube::Config::new("http://127.0.0.1:1/".parse().expect("test url")),
            CacheLimits {
                size: 1,
                ttl: Duration::from_secs(1)
            },
        )
        .identify(&HeaderMap::new())
        .is_ok()
    );
}

#[test]
fn the_metrics_label_reflects_how_the_deployment_identifies_callers() {
    assert_eq!(
        AuthState::new(
            header_auth(None),
            kube::Config::new("http://127.0.0.1:1/".parse().expect("test url")),
            CacheLimits {
                size: 1,
                ttl: Duration::from_secs(1)
            },
        )
        .mode_source(),
        IdentitySource::TrustedHeaders
    );
    assert_eq!(
        AuthState::unconfigured().mode_source(),
        IdentitySource::Anonymous
    );
}
