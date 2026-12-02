use super::*;
use axum::Router;
use chrono::Utc;

use kopiur_api::common::RepositoryKind;
use kopiur_api::consts::DELETION_HELD_CONDITION;
use kopiur_api::{ManualRunMode, ObjectRef, RestoreSource, RestoreTarget, Snapshot};
use kopiur_ops::actions::restore::build_restore;
use kopiur_ops::maintenance::MaintenanceTarget;
use kopiur_ops::replication::ReplicationKind;
use kopiur_ops::suspend::{self, SuspendReport, SuspendableKind};

use kopiur_ui_model::requests::{
    MaintenanceRunBody, ReplicationRunBody, RepositoryRefBody, RestoreBody,
};
use kopiur_ui_model::views::{ActionReceipt, SnapshotRefView};

use crate::AppState;
use crate::api::ops_ctx_in;
use crate::api::problem::ApiError;

use super::receipts::{created_ref, hold_note, not_found, requested, suspend_note};
use super::restore_mapping::restore_request;
use super::targets::{
    REPLICATION_KINDS, SUSPENDABLE_KINDS, action_namespace, maintenance_target, manual_run_mode,
    replication_kind, replication_kind_label, repository_kind, repository_ref, require_namespace,
    suspendable_kind,
};

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode as Status};
use axum::routing::get;
use http_body_util::BodyExt as _;
use kopiur_ui_model::problem::Problem;
use tower::ServiceExt as _;

use crate::auth::csrf;

// --- helpers ------------------------------------------------------------

/// Round-trip a JSON value through the wire type, the way the apiserver's
/// clients do — never YAML straight into a typed value (see the
/// api-conventions rule on externally-tagged enums).
fn body_from(value: serde_json::Value) -> RestoreBody {
    serde_json::from_value(value).expect("a RestoreBody fixture must deserialize")
}

/// The `Restore` one body would create, as JSON — the shape that actually
/// reaches the apiserver.
fn built_spec(value: serde_json::Value) -> serde_json::Value {
    let body = body_from(value);
    let request = restore_request(&body).expect("the fixture must map cleanly");
    let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 9, 8, 12, 0, 0).unwrap();
    let restore = build_restore(&request, &body.namespace, now);
    serde_json::to_value(&restore).expect("a Restore serializes")
}

/// The minimal `pvcRef` target, so a source-focused fixture stays readable.
fn pvc_ref_target() -> serde_json::Value {
    serde_json::json!({ "pvcRef": { "name": "data" } })
}

/// The minimal `snapshotRef` source, for the target-focused fixtures.
fn snapshot_ref_source() -> serde_json::Value {
    serde_json::json!({ "snapshotRef": { "name": "nightly-1" } })
}

async fn problem_of(response: axum::response::Response) -> Problem {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("problem+json")
}

/// An app carrying only this module's router, mounted the way [`crate::app`]
/// mounts it: the CSRF guard inside, the identity middleware outside.
///
/// The middleware matters even though no test here reaches a cluster —
/// `CurrentIdentity` is a `FromRequestParts` extractor, so it runs *before*
/// the body is read. Without it every request would stop at a 500 and the
/// body-rejection path below would never be exercised. The default
/// [`crate::auth::AuthState`] identifies every caller as one inert anonymous
/// user whose client can reach nothing, which is exactly what these tests
/// want: identity resolves, and any handler that gets as far as the
/// apiserver fails to connect instead of touching a real cluster.
fn app() -> Router {
    let state = test_state();
    Router::new()
        .merge(router())
        // Present only so a 404 in these tests means "no such route" rather
        // than "the router has no fallback".
        .route("/unclaimed", get(|| async { "unclaimed" }))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::identity_middleware,
        ))
        .with_state(state)
}

fn test_state() -> AppState {
    use crate::config::*;
    let provider = Arc::new(kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"));
    AppState {
        cfg: Arc::new(UiConfig {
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
        }),
        metrics: Arc::new(crate::metrics::UiMetrics::new(provider)),
        readiness: Arc::new(crate::ops_listener::Readiness::new(
            crate::static_files::is_placeholder(),
        )),
        // `AuthState::new`, not `unconfigured()`: the latter refuses every
        // request with `NotWired` (a deliberate fail-closed), which would
        // stop each of these tests at a 500 before the body is ever read.
        // The base config still points at 127.0.0.1:1, so a handler that
        // reaches the apiserver fails to connect rather than touching a
        // cluster.
        auth: Arc::new(crate::auth::AuthState::new(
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
            },
            kube::Config::new("http://127.0.0.1:1/".parse().expect("test url")),
            CacheLimits {
                size: 8,
                ttl: std::time::Duration::from_secs(600),
            },
        )),
        source: Arc::new(crate::cache::Source::Impersonated),
        sessions: Arc::new(crate::browse::session_pool::SessionPool::default()),
    }
}

/// A request the CSRF guard lets through.
fn spa_request(method: &str, uri: &str, body: &str) -> HttpRequest<Body> {
    let mut builder = HttpRequest::builder()
        .method(method)
        .uri(uri)
        .header(csrf::REQUEST_HEADER, csrf::REQUEST_HEADER_VALUE)
        .header("sec-fetch-site", "same-origin");
    if !body.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    builder
        .body(Body::from(body.to_string()))
        .expect("test request")
}

mod kind_tables;
mod namespaces_and_targets;
mod receipts;
mod restore_mapping;
mod routing_and_bodies;
