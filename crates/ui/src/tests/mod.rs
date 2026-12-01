use super::*;
use axum::body::Body as ReqBody;
use axum::http::Request as HttpRequest;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

fn test_state() -> AppState {
    // A closed port: any handler that reached the cluster fails loudly
    // rather than passing for the wrong reason.
    test_state_at("http://127.0.0.1:1/")
}

fn test_state_at(cluster_url: &str) -> AppState {
    let provider = Arc::new(kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"));
    let cfg = test_config();
    AppState {
        metrics: Arc::new(UiMetrics::new(provider)),
        readiness: Arc::new(Readiness::new(static_files::is_placeholder())),
        auth: Arc::new(auth::AuthState::new(
            cfg.auth.clone(),
            kube::Config::new(cluster_url.parse().expect("a literal URL parses as a Uri")),
            cfg.client_cache.clone(),
        )),
        source: Arc::new(cache::Source::Impersonated),
        sessions: Arc::new(browse::session_pool::SessionPool::default()),
        cfg: Arc::new(cfg),
    }
}

fn test_config() -> UiConfig {
    use crate::config::*;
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

mod downloads;
mod spa_and_headers;
mod timeouts;
