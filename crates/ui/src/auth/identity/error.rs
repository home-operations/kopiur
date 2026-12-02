//! [`AuthError`]: every way a request fails to establish who the caller is.

use crate::config::GroupsFormat;

/// Everything that can go wrong establishing who a caller is.
///
/// Each variant maps to exactly one status code in [`crate::api::problem`], and
/// each message states what happened, why, and what to do — an operator reading a
/// 401 in the browser's network tab should not have to read this source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// No identity was presented, and none is configured as a fallback.
    #[error(
        "no caller identity was presented{}. \
         Fix: open the UI through the authenticating proxy, or set KOPIUR_UI_ANONYMOUS_USER \
         with KOPIUR_UI_ANONYMOUS_FALLBACK=true to give such requests a fixed identity",
        .expected_header.as_ref().map(|h| format!(" in the {h} header")).unwrap_or_default()
    )]
    NoIdentity {
        /// The header the proxy was expected to set, when header mode is active.
        expected_header: Option<String>,
    },

    /// A configured identity header carried something that cannot be a
    /// Kubernetes principal.
    #[error(
        "the {header} header is not a usable identity: {reason}. \
         Fix: correct what the authenticating proxy puts in {header}"
    )]
    InvalidHeaderValue {
        /// The header whose value was refused.
        header: String,
        /// What is wrong with it.
        reason: String,
    },

    /// A user or group the UI refuses to impersonate.
    #[error(
        "refusing to impersonate {principal:?}: {why}. \
         Fix: have the proxy send the caller's real user and groups, and bind kopiur-ui-user \
         to them"
    )]
    ForbiddenPrincipal {
        /// The offending user or group.
        principal: String,
        /// Why it is refused.
        why: &'static str,
    },

    /// The groups header's value is not in the configured [`GroupsFormat`].
    #[error(
        "the {header} header is not a {format} groups list: {reason}. \
         Fix: set ui.auth.groupsFormat (KOPIUR_UI_GROUPS_FORMAT) to the encoding your proxy \
         sends — delimited for oauth2-proxy, base64Json for Envoy Gateway claimToHeaders, json \
         for a plain JSON array"
    )]
    MalformedGroupsHeader {
        /// The groups header.
        header: String,
        /// The format it was read as.
        format: GroupsFormat,
        /// What is wrong with it.
        reason: String,
    },

    /// More groups than the UI will impersonate on one request.
    #[error(
        "the caller sent {count} groups; kopiur-ui accepts at most {max}. \
         Fix: send fewer groups from the proxy, or set KOPIUR_UI_ALLOWED_GROUPS to the groups \
         that grant kopiur access"
    )]
    TooManyGroups {
        /// How many groups were asserted.
        count: usize,
        /// The bound.
        max: usize,
    },

    /// Header mode is configured with a shared secret and the request had none.
    #[error(
        "the request carried no proxy shared secret. \
         Fix: have the proxy send the secret in X-Kopiur-Proxy-Token, matching \
         KOPIUR_UI_PROXY_SECRET_FILE"
    )]
    ProxySecretMissing,

    /// The process is running on the placeholder
    /// [`super::AuthState::unconfigured`] — nothing resolved a real
    /// configuration into it.
    ///
    /// A build bug, never a caller error, and deliberately not a fallback: the
    /// alternative to refusing is serving requests as *some* identity nobody
    /// chose.
    ///
    /// [`super::AuthState::unconfigured`]: crate::auth::AuthState::unconfigured
    #[error(
        "kopiur-ui was started without wiring its authentication state, so it refuses every \
         request. \
         Fix: this is a kopiur-ui bug; report it at \
         https://github.com/home-operations/kopiur/issues"
    )]
    NotWired,

    /// The presented shared secret is not the configured one.
    #[error(
        "the proxy shared secret in X-Kopiur-Proxy-Token is wrong. \
         Fix: give the proxy and kopiur-ui the same Secret, and restart both after rotating it"
    )]
    ProxySecretMismatch,
}
