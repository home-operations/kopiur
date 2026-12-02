//! What a browser actually sees: [`kopiur_ui::app`] with every layer on it.
//!
//! The unit tests in `crates/ui/src/**` each mount one router behind one
//! middleware, which is the right shape for testing a handler's decisions and
//! the wrong shape for testing the *wiring*. Almost every mistake this file
//! guards against is invisible there: a browse route merged outside the identity
//! layer (401 becomes a runtime 500), a security header applied to the nest point
//! instead of the merged whole (missing on exactly the routes that stream user
//! data), an unmatched `/api` path falling through to the SPA (the SPA parsing
//! `<!doctype html>` as JSON), a metrics label built from the raw path (unbounded
//! cardinality, from a path any caller controls).
//!
//! So everything here goes through the real `app()`, in header mode with a proxy
//! secret — the production posture — and every assertion reads the body and
//! checks the problem `type`, not just the status. A status code is not a
//! contract; the SPA switches on the `type` URN.
//!
//! # Why there is no fake apiserver
//!
//! There is nowhere to put one. `AppState` holds no `kube::Client`: handlers get
//! theirs from `AuthState`'s per-identity cache, built from a base
//! `kube::Config`. That config points at a closed port here, which is exactly
//! what these tests want — a request that reached a handler fails loudly on
//! connect rather than passing for the wrong reason, so a refusal asserted below
//! is a refusal the layers really made.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY, WWW_AUTHENTICATE,
    X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, Request, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

use kopiur_ui::config::{
    self, AuthConfig, AuthMode, CacheLimits, DEFAULT_ADDR, DEFAULT_CLIENT_CACHE_SIZE,
    DEFAULT_GROUPS_SEPARATOR, DEFAULT_MAX_DOWNLOAD_BYTES, DEFAULT_MAX_EXEC_GLOBAL,
    DEFAULT_MAX_EXEC_PER_IDENTITY, DEFAULT_MAX_MANIFEST_BYTES, DEFAULT_MAX_SESSION_STARTS,
    DEFAULT_OPS_ADDR, DEFAULT_SAR_CACHE_SIZE, DEFAULT_SNAPSHOT_LIST_CAP, SessionLimits, UiConfig,
};
use kopiur_ui::metrics::UiMetrics;
use kopiur_ui::ops_listener::Readiness;
use kopiur_ui::{AppState, app, auth, browse, cache, static_files};
use kopiur_ui_model::problem::Problem;

const USER_HEADER: &str = "x-forwarded-user";
const GROUPS_HEADER: &str = "x-forwarded-groups";
const PROXY_TOKEN_HEADER: &str = "x-kopiur-proxy-token";
const PROXY_SECRET: &str = "s3cr3t";

/// The SPA's CSRF marker header, spelled here so a rename in `auth::csrf` shows
/// up as a failing wiring test rather than a silently unguarded mutation.
const REQUEST_HEADER: &str = "x-kopiur-request";
const REQUEST_HEADER_VALUE: &str = "1";

// --- fixtures ---------------------------------------------------------------

/// The production posture: a proxy asserts the identity, and it must prove it
/// really is the proxy.
fn header_mode_config() -> UiConfig {
    UiConfig {
        addr: DEFAULT_ADDR.parse().expect("default addr"),
        ops_addr: DEFAULT_OPS_ADDR.parse().expect("default ops addr"),
        auth: AuthConfig {
            mode: AuthMode::Headers {
                user: HeaderName::from_static(USER_HEADER),
                groups: Some(HeaderName::from_static(GROUPS_HEADER)),
                anonymous_fallback: None,
            },
            groups_separator: DEFAULT_GROUPS_SEPARATOR.to_string(),
            groups_format: kopiur_ui::config::GroupsFormat::Delimited,
            email_header: None,
            extra_keys: Vec::new(),
            allowed_groups: None,
            proxy_secret: Some(PROXY_SECRET.as_bytes().to_vec()),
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

/// The state `app()` is built from, plus the metrics handle so a test can read
/// back what a request recorded.
fn state_from(cfg: UiConfig) -> (AppState, Arc<UiMetrics>) {
    let metrics = Arc::new(UiMetrics::new(Arc::new(
        kopiur_telemetry::MetricsProvider::new("kopiur-ui-router-test"),
    )));
    let state = AppState {
        metrics: Arc::clone(&metrics),
        readiness: Arc::new(Readiness::new(static_files::is_placeholder())),
        // A real `AuthState::new`, never `unconfigured()`: the placeholder is
        // fail-closed and 500s every request, which would mask every refusal
        // these tests exist to assert.
        auth: Arc::new(auth::AuthState::new(
            cfg.auth.clone(),
            kube::Config::new(
                "http://127.0.0.1:1/"
                    .parse()
                    .expect("a literal URL parses as a Uri"),
            ),
            cfg.client_cache.clone(),
        )),
        source: Arc::new(cache::Source::Impersonated),
        sessions: Arc::new(browse::session_pool::SessionPool::default()),
        cfg: Arc::new(cfg),
    };
    (state, metrics)
}

fn router() -> Router {
    app(state_from(header_mode_config()).0)
}

/// A request builder already carrying a valid proxy token and identity.
fn as_alice(method: &str, uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(USER_HEADER, "alice")
        .header(GROUPS_HEADER, "kopiur:viewer")
        .header(PROXY_TOKEN_HEADER, PROXY_SECRET)
}

fn anonymous(method: &str, uri: &str) -> axum::http::request::Builder {
    Request::builder().method(method).uri(uri)
}

/// Send one request through the real `app()` and keep everything about the
/// answer: a header nobody reads is a header that quietly disappears.
async fn send(request: Request<Body>) -> Answer {
    send_to(router(), request).await
}

async fn send_to(router: Router, request: Request<Body>) -> Answer {
    let response = router.oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    Answer {
        status,
        headers,
        body: bytes.to_vec(),
    }
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    /// The problem document, or a panic naming what came back instead — an
    /// assertion on a `type` that silently passed because the body was HTML
    /// would defeat the point of these tests.
    fn problem(&self) -> Problem {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "expected application/problem+json, got {} ({e}): {}",
                self.header(CONTENT_TYPE).unwrap_or("no content type"),
                String::from_utf8_lossy(&self.body),
            )
        })
    }

    fn header(&self, name: impl axum::http::header::AsHeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

mod boundary_and_headers;
mod identity_and_csrf;
mod metrics_and_bounds;
mod route_mounting;
