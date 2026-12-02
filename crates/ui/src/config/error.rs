//! [`ConfigError`]: every way [`UiArgs::resolve`](super::UiArgs::resolve)
//! refuses to start.

use super::{
    ACKNOWLEDGE_NO_PROXY_SECRET_ENV, ALLOWED_GROUPS_ENV, ANONYMOUS_FALLBACK_ENV,
    ANONYMOUS_GROUPS_ENV, ANONYMOUS_USER_ENV, EMAIL_HEADER_ENV, GROUPS_HEADER_ENV,
    PROXY_SECRET_FILE_ENV, USER_HEADER_ENV,
};
use std::path::PathBuf;

/// Why a configuration was refused. Every message names the environment
/// variable to change, because the operator's next action is always to edit a
/// chart value or an env var — not to read this source.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// Neither an identity header nor an explicit anonymous identity.
    #[error(
        "no identity source: neither {USER_HEADER_ENV} nor {ANONYMOUS_USER_ENV} is set, so \
         kopiur-ui cannot tell callers apart. Fix: set {USER_HEADER_ENV} to the header your \
         proxy sets (e.g. X-Forwarded-User), or set {ANONYMOUS_USER_ENV} to run as one fixed \
         identity."
    )]
    NoIdentitySource,

    /// A configured identity header name is one the UI reserves.
    #[error(
        "the header '{header}' is reserved and cannot carry an identity ('impersonate-*', \
         'authorization' and 'cookie' could be set by the caller). Fix: point \
         {USER_HEADER_ENV} / {GROUPS_HEADER_ENV} / {EMAIL_HEADER_ENV} at a header your proxy \
         sets, e.g. X-Forwarded-User."
    )]
    ReservedHeaderName {
        /// The offending header name, lowercased.
        header: String,
    },

    /// A configured header name is not a valid HTTP header name.
    #[error(
        "'{header}' is not a valid HTTP header name (use letters, digits, '-' and '_'). Fix: \
         correct {USER_HEADER_ENV} / {GROUPS_HEADER_ENV} / {EMAIL_HEADER_ENV}, e.g. \
         X-Forwarded-User."
    )]
    InvalidHeaderName {
        /// The rejected header name.
        header: String,
        /// The underlying parse failure.
        source: http::header::InvalidHeaderName,
    },

    /// Header mode without a proxy shared secret and without an acknowledgement.
    #[error(
        "{USER_HEADER_ENV} is set but {PROXY_SECRET_FILE_ENV} is empty, so anyone who can \
         reach kopiur-ui directly could send identity headers and become any user. Fix: mount \
         a shared secret, point {PROXY_SECRET_FILE_ENV} at it (chart: \
         ui.auth.proxySecret.existingSecret), and have the proxy send it as \
         X-Kopiur-Proxy-Token. If direct access is already blocked, set \
         {ACKNOWLEDGE_NO_PROXY_SECRET_ENV}=true."
    )]
    ProxySecretRequired,

    /// The proxy secret file could not be read (or was empty).
    #[error(
        "could not read the proxy shared secret at '{path}'. Fix: point \
         {PROXY_SECRET_FILE_ENV} at the mounted Secret's key, and make sure the file is \
         non-empty and readable."
    )]
    ProxySecretUnreadable {
        /// Path that could not be read.
        path: PathBuf,
        /// The underlying IO failure.
        source: std::io::Error,
    },

    /// The anonymous fallback was requested without an anonymous identity.
    #[error(
        "{ANONYMOUS_FALLBACK_ENV} is true but {ANONYMOUS_USER_ENV} is not set, so there is no \
         identity to fall back to. Fix: set {ANONYMOUS_USER_ENV} (and optionally \
         {ANONYMOUS_GROUPS_ENV}), or set {ANONYMOUS_FALLBACK_ENV}=false to reject such \
         requests with 401."
    )]
    AnonymousWithoutUser,

    /// A duration value was not `<integer><s|m|h>`.
    #[error(
        "{name}='{value}' is not a valid duration. Fix: use a whole number with s, m or h \
         (e.g. 60s, 15m, 1h), or unset it for the default."
    )]
    InvalidDuration {
        /// Environment variable the bad value came from.
        name: &'static str,
        /// The rejected value.
        value: String,
    },

    /// A bind address was not `host:port`.
    #[error(
        "{name}='{value}' is not a valid host:port. Fix: use e.g. [::]:8090, or 0.0.0.0:8090 \
         where IPv6 is disabled, or unset it for the default."
    )]
    InvalidAddr {
        /// Environment variable the bad value came from.
        name: &'static str,
        /// The rejected value.
        value: String,
        /// The underlying parse failure.
        source: std::net::AddrParseError,
    },

    /// `KOPIUR_UI_ALLOWED_GROUPS` was set but names no group.
    #[error(
        "{ALLOWED_GROUPS_ENV}='{value}' names no group. Fix: list the groups, comma-separated \
         (e.g. platform,sre), or unset {ALLOWED_GROUPS_ENV} to accept every group the proxy \
         sends."
    )]
    InvalidAllowedGroups {
        /// The rejected value, as configured.
        value: String,
    },

    /// An anonymous user or group is inside Kubernetes' reserved `system:` space.
    #[error(
        "'{group}' cannot be an anonymous identity: 'system:' names are reserved (only \
         system:authenticated is allowed). Fix: set {ANONYMOUS_USER_ENV} / \
         {ANONYMOUS_GROUPS_ENV} to an ordinary user and groups, and bind kopiur-ui-viewer or \
         kopiur-ui-user to them."
    )]
    ForbiddenAnonymousGroup {
        /// The rejected user or group name.
        group: String,
    },
}

// --- resolution -------------------------------------------------------------
