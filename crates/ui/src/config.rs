//! The single place for the web UI's runtime configuration: the clap surface
//! ([`UiArgs`]), the resolved config the rest of the crate consumes
//! ([`UiConfig`]), and the names of every environment variable `kopiur-ui`
//! reads. Every knob is a `--flag` with its `KOPIUR_*` env var as fallback
//! (flag > env > default); the env names are the chart contract and must never
//! change. OTLP/logging env names are owned by [`kopiur_telemetry::env`] and
//! re-exported here so callers have one import.
//!
//! # Why [`UiArgs::resolve`] fails closed
//!
//! `kopiur-ui` turns an HTTP request into an *impersonated* Kubernetes request.
//! Whoever the UI decides you are is who the apiserver enforces RBAC against, so
//! a configuration that leaves that decision ambiguous is not a degraded mode —
//! it is a privilege-escalation surface. Three rules follow from that, and each
//! one is a [`ConfigError`] rather than a warning:
//!
//! * **Identity must have a source.** With neither an identity header nor an
//!   explicit anonymous identity, every request would run as the UI's own
//!   ServiceAccount, which can impersonate. → [`ConfigError::NoIdentitySource`].
//! * **The trust boundary must be a real one.** Identity headers are trusted
//!   because a proxy sets them — but any pod in the cluster (or anyone with
//!   `services/proxy`) can also set them. Header mode therefore requires a shared
//!   secret the proxy proves it knows, or an explicit acknowledgement that
//!   something else (a mesh, a NetworkPolicy) closes that hole.
//!   → [`ConfigError::ProxySecretRequired`].
//! * **Reserved headers are never identity inputs.** A header named
//!   `Impersonate-User`, `Authorization` or `Cookie` either collides with the
//!   impersonation headers the UI emits itself or repurposes a credential the
//!   browser sends automatically. → [`ConfigError::ReservedHeaderName`].
//!
//! An empty string means "unset" everywhere, because a Helm chart routinely
//! renders a nulled value as `""` and clap consults the environment before
//! [`UiArgs::resolve`] can filter it.

/// OTLP + logging env var names, owned by the telemetry crate so `kopiur-ui`'s
/// callers have a single import for the whole environment surface.
pub use kopiur_telemetry::env::{
    KOPIUR_LOG_FORMAT, KOPIUR_OTEL_STRICT, OTEL_EXPORTER_OTLP_ENDPOINT, OTEL_EXPORTER_OTLP_HEADERS,
    OTEL_EXPORTER_OTLP_PROTOCOL, RUST_LOG,
};

mod args;
mod env;
mod error;
mod http_policy;
mod parse;
mod resolve;
mod resolved;

pub use args::{GroupsFormat, UiArgs};
pub use env::{
    ACKNOWLEDGE_NO_PROXY_SECRET_ENV, ADDR_ENV, ALLOWED_GROUPS_ENV, ANONYMOUS_FALLBACK_ENV,
    ANONYMOUS_GROUPS_ENV, ANONYMOUS_USER_ENV, CACHE_ENV, CLIENT_CACHE_SIZE_ENV,
    CLIENT_CACHE_TTL_ENV, CORS_ORIGINS_ENV, DEFAULT_ADDR, DEFAULT_CLIENT_CACHE_SIZE,
    DEFAULT_CLIENT_CACHE_TTL, DEFAULT_DOWNLOAD_CHUNK_TIMEOUT, DEFAULT_GROUPS_SEPARATOR,
    DEFAULT_MAX_DOWNLOAD_BYTES, DEFAULT_MAX_EXEC_GLOBAL, DEFAULT_MAX_EXEC_PER_IDENTITY,
    DEFAULT_MAX_MANIFEST_BYTES, DEFAULT_MAX_SESSION_STARTS, DEFAULT_OPS_ADDR,
    DEFAULT_SAR_CACHE_SIZE, DEFAULT_SAR_TTL, DEFAULT_SESSION_READY_TIMEOUT, DEFAULT_SESSION_TTL,
    DEFAULT_SNAPSHOT_LIST_CAP, DOWNLOAD_CHUNK_TIMEOUT_ENV, EMAIL_HEADER_ENV, FIELD_MANAGER,
    GROUPS_FORMAT_ENV, GROUPS_HEADER_ENV, GROUPS_SEPARATOR_ENV, IMPERSONATE_EXTRA_KEYS_ENV,
    MAX_DOWNLOAD_BYTES_ENV, MAX_EXEC_GLOBAL_ENV, MAX_EXEC_PER_IDENTITY_ENV, MAX_MANIFEST_BYTES_ENV,
    MAX_SESSION_STARTS_ENV, MOVER_IMAGE_ENV, MOVER_IMAGE_PULL_SECRETS_ENV, OPERATOR_NAMESPACE_ENV,
    OPS_ADDR_ENV, PROXY_SECRET_FILE_ENV, SAR_CACHE_SIZE_ENV, SAR_TTL_ENV,
    SESSION_READY_TIMEOUT_ENV, SESSION_TTL_ENV, SNAPSHOT_LIST_CAP_ENV, TLS_CERT_ENV, TLS_KEY_ENV,
    USER_HEADER_ENV,
};
pub use error::ConfigError;
pub use http_policy::{
    API_CACHE_CONTROL, API_REQUEST_TIMEOUT, CACHE_SYNC_TIMEOUT, CONTENT_SECURITY_POLICY,
    MAX_CONCURRENT_API_REQUESTS, MAX_REQUEST_BODY_BYTES, REFERRER_POLICY, UNMATCHED_ROUTE,
    X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
pub use resolved::{
    AnonymousIdentity, AuthConfig, AuthMode, CacheLimits, SessionLimits, TlsPaths, UiConfig,
    WireLimits,
};

#[cfg(test)]
mod tests;
