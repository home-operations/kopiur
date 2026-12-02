//! The resolved configuration the rest of the crate consumes: [`UiConfig`] and
//! its sub-objects.

use super::GroupsFormat;
use http::header::HeaderName;
use std::collections::BTreeSet;
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// Everything `kopiur-ui` needs at runtime, with every value already parsed and
/// every fail-closed rule already enforced. Built once in `main` and shared
/// behind an `Arc`; nothing downstream re-reads the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiConfig {
    /// Bind address for the app server.
    pub addr: SocketAddr,
    /// Bind address for the ops server.
    pub ops_addr: SocketAddr,
    /// How a request's identity is established, and what may be impersonated.
    pub auth: AuthConfig,
    /// The operator's own namespace, when known.
    pub operator_namespace: Option<String>,
    /// Container image browse-session pods run, when overridden.
    pub mover_image: Option<String>,
    /// `imagePullSecrets` names for browse-session pods, used with a pinned
    /// [`mover_image`](Self::mover_image) (trimmed, deduplicated in order).
    pub mover_image_pull_secrets: Vec<String>,
    /// Whether reads go through watch-fed reflector stores.
    pub cache_enabled: bool,
    /// Browse-session lifetimes and concurrency caps.
    pub session: SessionLimits,
    /// Largest single file download, in bytes.
    pub download_max_bytes: u64,
    /// How long a download may make no progress before it is abandoned.
    pub download_chunk_timeout: Duration,
    /// Largest buffered kopia JSON manifest, in bytes.
    pub manifest_max_bytes: u64,
    /// Largest accepted `limit` on the snapshot list endpoint.
    pub snapshot_list_cap: usize,
    /// Bounds on the per-identity impersonating client cache.
    pub client_cache: CacheLimits,
    /// How long a `SubjectAccessReview` answer is reused.
    pub sar_ttl: Duration,
    /// Maximum `SubjectAccessReview` answers retained across all identities.
    pub sar_cache_size: usize,
    /// Serving certificate, when the UI terminates TLS itself.
    pub tls: Option<TlsPaths>,
    /// Cross-origin allowlist for `/api`. Empty in every production deployment.
    pub cors_origins: Vec<String>,
}

/// The two byte caps a `SessionInfo` publishes to the SPA.
///
/// A published copy of what the server already enforces, so the browse file
/// table can disable an oversized entry *with the reason* instead of navigating
/// into a refusal it cannot read: `GET …/file` is a top-level navigation, so its
/// `413 download-too-large` problem is rendered by the browser as a tab full of
/// JSON that the SPA never observes.
///
/// A separate type rather than two arguments so a caller cannot swap them, and
/// so tests can build one without a whole [`UiConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireLimits {
    /// [`UiConfig::download_max_bytes`], as the wire carries it.
    pub download_max_bytes: i64,
    /// [`UiConfig::manifest_max_bytes`], as the wire carries it.
    pub manifest_max_bytes: i64,
}

impl WireLimits {
    /// The running deployment's caps — never the defaults, which is the whole
    /// point: an operator who raised `KOPIUR_UI_MAX_DOWNLOAD_BYTES` and got a UI
    /// that still refused at 1 GiB would have configured nothing.
    pub fn from_config(cfg: &UiConfig) -> Self {
        Self {
            download_max_bytes: wire_bytes(cfg.download_max_bytes),
            manifest_max_bytes: wire_bytes(cfg.manifest_max_bytes),
        }
    }
}

/// **Pure.** A configured byte cap as the wire carries it.
///
/// The caps are `u64` here and `i64` on the wire, because they travel through
/// `JSON.parse` and land as a JavaScript `number`. A cap beyond `i64::MAX`
/// saturates rather than wrapping: saturating publishes a bound no *larger* than
/// the one the server enforces, so the client's pre-check can only ever be
/// stricter than the refusal. Wrapping would publish a negative cap and disable
/// every file in the table.
pub(super) fn wire_bytes(bytes: u64) -> i64 {
    i64::try_from(bytes).unwrap_or(i64::MAX)
}

/// How a request's identity is established, and the bounds on what the UI will
/// impersonate once it has one.
///
/// [`fmt::Debug`] is hand-written: `proxy_secret` is a credential, and the whole
/// config is logged at startup.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthConfig {
    /// Header mode or anonymous-only mode.
    pub mode: AuthMode,
    /// Separator splitting the groups header's value. Only read when
    /// `groups_format` is [`GroupsFormat::Delimited`].
    pub groups_separator: String,
    /// How the groups header's value is encoded.
    pub groups_format: GroupsFormat,
    /// Header carrying the caller's email address, when configured.
    pub email_header: Option<HeaderName>,
    /// `userextras` keys the UI may impersonate. Exactly the keys named here
    /// appear as `userextras/<key>` in the UI's ClusterRole.
    pub extra_keys: Vec<String>,
    /// Allowlist of impersonatable groups. `None` means "whatever the proxy
    /// asserts"; `Some` is enforced here AND as `resourceNames` in RBAC.
    pub allowed_groups: Option<BTreeSet<String>>,
    /// Shared secret the proxy must present in `X-Kopiur-Proxy-Token`. `None`
    /// only when the operator acknowledged running without one.
    pub proxy_secret: Option<Vec<u8>>,
}

impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthConfig")
            .field("mode", &self.mode)
            .field("groups_separator", &self.groups_separator)
            .field("groups_format", &self.groups_format)
            .field("email_header", &self.email_header)
            .field("extra_keys", &self.extra_keys)
            .field("allowed_groups", &self.allowed_groups)
            // Never the bytes: this struct is inside `UiConfig`, which is logged
            // at startup and could appear in any `?err` chain.
            .field(
                "proxy_secret",
                &self.proxy_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Where a request's identity comes from. An enum, not a bag of `Option`s: every
/// call site `match`es it exhaustively, so "header mode with a fallback" and
/// "anonymous-only" can never be confused for one another, and a future third
/// mode cannot compile until every handler accounts for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthMode {
    /// A proxy asserts the identity in headers. A request without the user
    /// header is a 401 unless `anonymous_fallback` is set.
    Headers {
        /// Header carrying the username.
        user: HeaderName,
        /// Header carrying the groups, when configured.
        groups: Option<HeaderName>,
        /// Opt-in identity used when the user header is absent.
        anonymous_fallback: Option<AnonymousIdentity>,
    },
    /// No identity header is configured: every request runs as this one fixed,
    /// explicitly-chosen identity.
    AnonymousOnly(AnonymousIdentity),
}

/// The fixed identity anonymous mode impersonates. Always explicit — the UI
/// never invents one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnonymousIdentity {
    /// Username to impersonate.
    pub user: String,
    /// Groups to impersonate alongside `user`.
    pub groups: Vec<String>,
}

/// Browse-session lifetimes and concurrency caps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLimits {
    /// Idle lifetime of a session pod.
    pub ttl: Duration,
    /// How long `POST …/session` waits for the pod to become ready.
    pub ready_timeout: Duration,
    /// Cap on concurrent session-pod creations.
    pub max_starts: usize,
    /// Cap on concurrent `pods/exec` calls per identity.
    pub max_exec_per_identity: usize,
    /// Process-wide cap on concurrent `pods/exec` calls.
    pub max_exec_global: usize,
}

/// Bounds on the per-identity impersonating client cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheLimits {
    /// Maximum entries retained.
    pub size: usize,
    /// Idle lifetime of an entry.
    pub ttl: Duration,
}

/// Paths to the UI's own serving certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsPaths {
    /// PEM certificate chain.
    pub cert: PathBuf,
    /// PEM private key.
    pub key: PathBuf,
}

// --- errors -----------------------------------------------------------------
