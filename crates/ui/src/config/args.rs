//! The clap surface: [`UiArgs`], raw as parsed, and the [`GroupsFormat`] enum
//! it selects between.

use std::fmt;

use clap::{ArgAction, Parser, ValueEnum};
// clap value parser for the boolean flags, parameterised by the flag's own
// default: empty ≡ unset → `DEFAULT`, never a fixed `false` (Helm renders a
// nulled `ui.cache` as `KOPIUR_UI_CACHE=""`, which must not turn the read cache
// off). The `DEFAULT` must match the flag's `default_value_t`; they sit on
// adjacent lines at each declaration, and
// `every_boolean_flag_treats_an_empty_env_var_as_unset` asserts the pairing.
use kopiur_api::env::flag_bool;

use super::{
    ACKNOWLEDGE_NO_PROXY_SECRET_ENV, ADDR_ENV, ALLOWED_GROUPS_ENV, ANONYMOUS_FALLBACK_ENV,
    ANONYMOUS_GROUPS_ENV, ANONYMOUS_USER_ENV, CACHE_ENV, CLIENT_CACHE_SIZE_ENV,
    CLIENT_CACHE_TTL_ENV, CORS_ORIGINS_ENV, DEFAULT_ADDR, DEFAULT_CLIENT_CACHE_SIZE,
    DEFAULT_CLIENT_CACHE_TTL, DEFAULT_DOWNLOAD_CHUNK_TIMEOUT, DEFAULT_GROUPS_SEPARATOR,
    DEFAULT_MAX_DOWNLOAD_BYTES, DEFAULT_MAX_EXEC_GLOBAL, DEFAULT_MAX_EXEC_PER_IDENTITY,
    DEFAULT_MAX_MANIFEST_BYTES, DEFAULT_MAX_SESSION_STARTS, DEFAULT_OPS_ADDR,
    DEFAULT_SAR_CACHE_SIZE, DEFAULT_SAR_TTL, DEFAULT_SESSION_READY_TIMEOUT, DEFAULT_SESSION_TTL,
    DEFAULT_SNAPSHOT_LIST_CAP, DOWNLOAD_CHUNK_TIMEOUT_ENV, EMAIL_HEADER_ENV, GROUPS_FORMAT_ENV,
    GROUPS_HEADER_ENV, GROUPS_SEPARATOR_ENV, IMPERSONATE_EXTRA_KEYS_ENV, MAX_DOWNLOAD_BYTES_ENV,
    MAX_EXEC_GLOBAL_ENV, MAX_EXEC_PER_IDENTITY_ENV, MAX_MANIFEST_BYTES_ENV, MAX_SESSION_STARTS_ENV,
    MOVER_IMAGE_ENV, MOVER_IMAGE_PULL_SECRETS_ENV, OPERATOR_NAMESPACE_ENV, OPS_ADDR_ENV,
    PROXY_SECRET_FILE_ENV, SAR_CACHE_SIZE_ENV, SAR_TTL_ENV, SESSION_READY_TIMEOUT_ENV,
    SESSION_TTL_ENV, SNAPSHOT_LIST_CAP_ENV, TLS_CERT_ENV, TLS_KEY_ENV, USER_HEADER_ENV,
};

/// How the groups header carries its list.
///
/// Explicit, never sniffed: the groups header is a trust boundary, and a format
/// guessed per request would let a group name that happens to be valid base64
/// change meaning. A misconfiguration is instead reported loudly (a startup-
/// independent warning in [`crate::auth::identity`]) when the default format
/// sees a value that looks like Envoy's encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum GroupsFormat {
    /// A plain list split on [`GROUPS_SEPARATOR_ENV`], e.g. `admins,dev`.
    /// What oauth2-proxy and most header-auth proxies emit.
    #[default]
    #[value(name = "delimited")]
    Delimited,
    /// A JSON array of strings, e.g. `["admins","dev"]`.
    #[value(name = "json")]
    Json,
    /// A base64-encoded JSON array of strings, e.g. `WyJhZG1pbnMiXQ==`. What
    /// Envoy Gateway's `claimToHeaders` emits for an array claim like `groups`.
    #[value(name = "base64Json", alias = "base64-json")]
    Base64Json,
}

impl fmt::Display for GroupsFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Delimited => "delimited",
            Self::Json => "json",
            Self::Base64Json => "base64Json",
        })
    }
}

/// `kopiur-ui`'s command-line/environment surface. Every field is a `--flag`
/// with a `KOPIUR_*` env fallback (flag > env > default); the env names are the
/// chart contract. Values are RAW here — empty-string filtering, parsing and
/// every fail-closed rule live in [`UiArgs::resolve`], because the chart may
/// render an env var as `""` and that has always meant "unset".
#[derive(Debug, Clone, Parser)]
#[command(
    name = "kopiur-ui",
    version,
    about = "Kopiur web UI backend: impersonating read/action API over the Kopiur CRDs"
)]
pub struct UiArgs {
    /// Bind address for the app server (the SPA and /api).
    #[arg(long, env = ADDR_ENV, default_value = DEFAULT_ADDR)]
    pub addr: String,

    /// Bind address for the ops server (/metrics, /healthz, /readyz).
    #[arg(long, env = OPS_ADDR_ENV, default_value = DEFAULT_OPS_ADDR)]
    pub ops_addr: String,

    /// Header the authenticating proxy puts the username in, e.g.
    /// X-Forwarded-User. Setting it selects header mode.
    #[arg(long, env = USER_HEADER_ENV)]
    pub user_header: Option<String>,

    /// Header carrying the caller's groups.
    #[arg(long, env = GROUPS_HEADER_ENV)]
    pub groups_header: Option<String>,

    /// Separator the groups header uses.
    #[arg(long, env = GROUPS_SEPARATOR_ENV, default_value = DEFAULT_GROUPS_SEPARATOR)]
    pub groups_separator: String,

    /// How the groups header is encoded: delimited, json, or base64Json.
    #[arg(long, env = GROUPS_FORMAT_ENV, value_enum, default_value_t = GroupsFormat::Delimited)]
    pub groups_format: GroupsFormat,

    /// Header carrying the caller's email address (display only).
    #[arg(long, env = EMAIL_HEADER_ENV)]
    pub email_header: Option<String>,

    /// Comma-separated userextras keys the UI may impersonate.
    #[arg(long, env = IMPERSONATE_EXTRA_KEYS_ENV)]
    pub impersonate_extra_keys: Option<String>,

    /// Comma-separated allowlist of impersonatable groups.
    #[arg(long, env = ALLOWED_GROUPS_ENV)]
    pub allowed_groups: Option<String>,

    /// Username for anonymous-only mode (and for the opt-in header-mode fallback).
    #[arg(long, env = ANONYMOUS_USER_ENV)]
    pub anonymous_user: Option<String>,

    /// Comma-separated groups paired with --anonymous-user.
    #[arg(long, env = ANONYMOUS_GROUPS_ENV)]
    pub anonymous_groups: Option<String>,

    /// Opt-in: serve header-mode requests with no identity header as the
    /// anonymous identity instead of 401.
    //
    // Not `ArgAction::SetTrue`: that action cannot consume an env value, and
    // the chart sets `KOPIUR_UI_ANONYMOUS_FALLBACK=true`/`false`.
    // `num_args = 0..=1` keeps the bare `--anonymous-fallback` form working.
    #[arg(long, env = ANONYMOUS_FALLBACK_ENV, action = ArgAction::Set,
          num_args = 0..=1, default_value_t = false, default_missing_value = "true",
          value_parser = flag_bool::<false>)]
    pub anonymous_fallback: bool,

    /// File holding the shared secret the proxy presents in X-Kopiur-Proxy-Token.
    #[arg(long, env = PROXY_SECRET_FILE_ENV)]
    pub proxy_secret_file: Option<String>,

    /// Acknowledge running header mode with no proxy shared secret.
    #[arg(long, env = ACKNOWLEDGE_NO_PROXY_SECRET_ENV, action = ArgAction::Set,
          num_args = 0..=1, default_value_t = false, default_missing_value = "true",
          value_parser = flag_bool::<false>)]
    pub acknowledge_no_proxy_secret: bool,

    /// **Debug builds only.** Allow the configured anonymous identity to be a
    /// `system:` principal (including `system:masters`).
    //
    // This exists for one purpose: a local smoke run against a throwaway kind
    // cluster, where the fastest way to see the UI work is to let it impersonate
    // `kubernetes-admin`/`system:masters` rather than to author RBAC first. It is
    // compiled out entirely by `#[cfg(debug_assertions)]`, so the released image
    // has no such flag, no such environment variable, and no code path that reads
    // one.
    //
    // It relaxes exactly one check — [`reject_system_identity`] over the
    // *operator-chosen* `KOPIUR_UI_ANONYMOUS_*` values. It cannot loosen what a
    // proxy may assert: header-mode principals go through
    // [`crate::auth::identity::is_forbidden_principal`], which has no escape
    // hatch at all.
    #[cfg(debug_assertions)]
    #[arg(long, action = ArgAction::Set, num_args = 0..=1, default_value_t = false,
          default_missing_value = "true", value_parser = flag_bool::<false>, hide = true)]
    pub dev_allow_system_groups: bool,

    /// The operator's own namespace (the chart injects it via the downward API).
    #[arg(long = "operator-namespace", env = OPERATOR_NAMESPACE_ENV)]
    pub operator_namespace: Option<String>,

    /// Container image browse-session pods run.
    #[arg(long, env = MOVER_IMAGE_ENV)]
    pub mover_image: Option<String>,

    /// Comma-separated imagePullSecrets names for browse-session pods.
    #[arg(long, env = MOVER_IMAGE_PULL_SECRETS_ENV)]
    pub mover_image_pull_secrets: Option<String>,

    /// Back reads with watch-fed reflector stores instead of per-request LISTs.
    #[arg(long, env = CACHE_ENV, action = ArgAction::Set,
          num_args = 0..=1, default_value_t = true, default_missing_value = "true",
          value_parser = flag_bool::<true>)]
    pub cache: bool,

    /// Idle lifetime of a browse-session pod (e.g. 15m).
    #[arg(long, env = SESSION_TTL_ENV, default_value = DEFAULT_SESSION_TTL)]
    pub session_ttl: String,

    /// How long to wait for a session pod to become ready (e.g. 300s).
    #[arg(long, env = SESSION_READY_TIMEOUT_ENV, default_value = DEFAULT_SESSION_READY_TIMEOUT)]
    pub session_ready_timeout: String,

    /// How long a download may make no progress before it is abandoned (e.g. 60s).
    #[arg(long, env = DOWNLOAD_CHUNK_TIMEOUT_ENV, default_value = DEFAULT_DOWNLOAD_CHUNK_TIMEOUT)]
    pub download_chunk_timeout: String,

    /// Cap on concurrent session-pod creations.
    #[arg(long, env = MAX_SESSION_STARTS_ENV, default_value_t = DEFAULT_MAX_SESSION_STARTS)]
    pub max_session_starts: usize,

    /// Cap on concurrent pods/exec calls per identity.
    #[arg(long, env = MAX_EXEC_PER_IDENTITY_ENV, default_value_t = DEFAULT_MAX_EXEC_PER_IDENTITY)]
    pub max_exec_per_identity: usize,

    /// Process-wide cap on concurrent pods/exec calls.
    #[arg(long, env = MAX_EXEC_GLOBAL_ENV, default_value_t = DEFAULT_MAX_EXEC_GLOBAL)]
    pub max_exec_global: usize,

    /// Largest single file download, in bytes.
    #[arg(long, env = MAX_DOWNLOAD_BYTES_ENV, default_value_t = DEFAULT_MAX_DOWNLOAD_BYTES)]
    pub max_download_bytes: u64,

    /// Largest kopia JSON manifest the UI will buffer, in bytes.
    #[arg(long, env = MAX_MANIFEST_BYTES_ENV, default_value_t = DEFAULT_MAX_MANIFEST_BYTES)]
    pub max_manifest_bytes: u64,

    /// Largest accepted `limit` on the snapshot list endpoint.
    #[arg(long, env = SNAPSHOT_LIST_CAP_ENV, default_value_t = DEFAULT_SNAPSHOT_LIST_CAP)]
    pub snapshot_list_cap: usize,

    /// How many per-identity impersonating kube clients to keep.
    #[arg(long, env = CLIENT_CACHE_SIZE_ENV, default_value_t = DEFAULT_CLIENT_CACHE_SIZE)]
    pub client_cache_size: usize,

    /// Idle lifetime of a cached impersonating client (e.g. 10m).
    #[arg(long, env = CLIENT_CACHE_TTL_ENV, default_value = DEFAULT_CLIENT_CACHE_TTL)]
    pub client_cache_ttl: String,

    /// How long a SubjectAccessReview answer is reused (e.g. 60s).
    #[arg(long, env = SAR_TTL_ENV, default_value = DEFAULT_SAR_TTL)]
    pub sar_ttl: String,

    /// How many SubjectAccessReview answers to retain.
    #[arg(long, env = SAR_CACHE_SIZE_ENV, default_value_t = DEFAULT_SAR_CACHE_SIZE)]
    pub sar_cache_size: usize,

    /// PEM certificate chain for serving the app port over HTTPS.
    #[arg(long, env = TLS_CERT_ENV)]
    pub tls_cert: Option<String>,

    /// PEM private key matching --tls-cert.
    #[arg(long, env = TLS_KEY_ENV)]
    pub tls_key: Option<String>,

    /// Comma-separated cross-origin allowlist for /api. Development only.
    #[arg(long, env = CORS_ORIGINS_ENV)]
    pub cors_origins: Option<String>,
}

// --- the resolved config ----------------------------------------------------
