//! The names of every `KOPIUR_*` environment variable `kopiur-ui` reads, and
//! the defaults each one falls back to. The env names are the chart contract
//! and must never change.

/// `metadata.managedFields` owner for every patch and apply `kopiur-ui` sends.
/// Distinct from the controller's manager so a field the UI set is attributable
/// to a human action in the UI, not to a reconcile.
pub const FIELD_MANAGER: &str = "kopiur-ui";

// --- bind addresses ---------------------------------------------------------

/// Address the user-facing HTTP server (the SPA + `/api`) binds to.
pub const ADDR_ENV: &str = "KOPIUR_UI_ADDR";

/// Default for [`ADDR_ENV`]. Dual-stack `[::]` so one bind serves IPv4 and IPv6
/// (a wildcard IPv6 bind also accepts IPv4 on Linux with the default
/// `net.ipv6.bindv6only=0`); set `0.0.0.0:8090` only where IPv6 is disabled in
/// the pod network namespace.
pub const DEFAULT_ADDR: &str = "[::]:8090";

/// Address the ops server (`/metrics`, `/healthz`, `/readyz`) binds to.
///
/// Deliberately a SECOND listener rather than routes on the app port: probes and
/// Prometheus must stay reachable from the monitoring namespace while the app
/// port is restricted to the authenticating proxy by a NetworkPolicy, and
/// `/metrics` must never sit behind the identity middleware.
pub const OPS_ADDR_ENV: &str = "KOPIUR_UI_OPS_ADDR";

/// Default for [`OPS_ADDR_ENV`]. See [`DEFAULT_ADDR`] on the `[::]` choice.
pub const DEFAULT_OPS_ADDR: &str = "[::]:8091";

// --- identity ---------------------------------------------------------------

/// Header carrying the authenticated username, injected by the proxy in front of
/// the UI (e.g. `X-Forwarded-User`). Setting it selects header mode.
pub const USER_HEADER_ENV: &str = "KOPIUR_UI_USER_HEADER";

/// Header carrying the caller's groups, split on [`GROUPS_SEPARATOR_ENV`].
/// Optional: an identity with no groups is valid.
pub const GROUPS_HEADER_ENV: &str = "KOPIUR_UI_GROUPS_HEADER";

/// Separator the groups header uses. oauth2-proxy emits `,`; some proxies use
/// `|` or `;`.
pub const GROUPS_SEPARATOR_ENV: &str = "KOPIUR_UI_GROUPS_SEPARATOR";

/// Default for [`GROUPS_SEPARATOR_ENV`].
pub const DEFAULT_GROUPS_SEPARATOR: &str = ",";

/// How the groups header's value is encoded: [`GroupsFormat`]. Envoy Gateway's
/// `claimToHeaders` base64-encodes an array claim and cannot be told not to, so
/// it needs `base64Json`; oauth2-proxy needs the default `delimited`.
///
/// [`GroupsFormat`]: super::GroupsFormat
pub const GROUPS_FORMAT_ENV: &str = "KOPIUR_UI_GROUPS_FORMAT";

/// Header carrying the caller's email address. Display only — never
/// impersonated, never used for authorization.
pub const EMAIL_HEADER_ENV: &str = "KOPIUR_UI_EMAIL_HEADER";

/// Comma-separated `userextras` keys the UI may impersonate. Each one becomes a
/// `userextras/<key>` resource in the UI's ClusterRole, so the RBAC is an exact
/// list and never `userextras/*`.
pub const IMPERSONATE_EXTRA_KEYS_ENV: &str = "KOPIUR_UI_IMPERSONATE_EXTRA_KEYS";

/// Comma-separated allowlist of groups the UI may impersonate. Unset means "any
/// group the proxy asserts"; set, it both filters inbound groups and renders as
/// `resourceNames` on the `groups` impersonate rule, so the apiserver enforces
/// the same list the UI does.
pub const ALLOWED_GROUPS_ENV: &str = "KOPIUR_UI_ALLOWED_GROUPS";

/// Username every request runs as when no identity header is configured
/// (anonymous-only mode), or when [`ANONYMOUS_FALLBACK_ENV`] lets a
/// header-mode request without the header through.
pub const ANONYMOUS_USER_ENV: &str = "KOPIUR_UI_ANONYMOUS_USER";

/// Comma-separated groups paired with [`ANONYMOUS_USER_ENV`].
pub const ANONYMOUS_GROUPS_ENV: &str = "KOPIUR_UI_ANONYMOUS_GROUPS";

/// Opt-in: in header mode, serve a request whose identity header is absent as
/// the anonymous identity instead of rejecting it with 401.
///
/// Off by default and never implicit — a silent downgrade from "the proxy said
/// who you are" to "everyone is this fixed user" is the failure mode this flag
/// exists to make deliberate and visible (it also shows up on
/// `kopiur_ui_requests_total{identity_source}`).
pub const ANONYMOUS_FALLBACK_ENV: &str = "KOPIUR_UI_ANONYMOUS_FALLBACK";

/// Path to a file holding the shared secret the proxy must present in
/// `X-Kopiur-Proxy-Token`. The chart mounts it from a Secret.
pub const PROXY_SECRET_FILE_ENV: &str = "KOPIUR_UI_PROXY_SECRET_FILE";

/// Acknowledge running header mode WITHOUT a proxy shared secret. Mirrors the
/// repository CRDs' `acknowledgeInsecure`: the unsafe posture stays reachable,
/// but only for someone who wrote down that they meant it.
pub const ACKNOWLEDGE_NO_PROXY_SECRET_ENV: &str = "KOPIUR_UI_ACKNOWLEDGE_NO_PROXY_SECRET";

// --- operator wiring --------------------------------------------------------

/// The operator's own namespace (the chart injects it via the downward API).
/// Names where browse-session Jobs land and where doctor's namespaced
/// controller check looks.
pub const OPERATOR_NAMESPACE_ENV: &str = "KOPIUR_NAMESPACE";

/// Container image browse-session pods run. Shares the controller's env name so
/// one chart value stamps both.
pub const MOVER_IMAGE_ENV: &str = "KOPIUR_MOVER_IMAGE";

/// Comma-separated registry Secret NAMES set as `imagePullSecrets` on
/// browse-session pods. Shares the controller's env name so one chart value
/// (the merged `global.imagePullSecrets` + `imagePullSecrets`) stamps both
/// (#579). Each Secret must exist in the namespace the session pod runs in.
pub const MOVER_IMAGE_PULL_SECRETS_ENV: &str = "KOPIUR_MOVER_IMAGE_PULL_SECRETS";

/// Whether to back reads with watch-fed reflector stores under the UI's own
/// ServiceAccount (SAR-gated per identity) instead of one impersonated LIST per
/// request. On by default: it is the difference between a page load costing one
/// apiserver call and costing a dozen.
pub const CACHE_ENV: &str = "KOPIUR_UI_CACHE";

// --- browse sessions --------------------------------------------------------

/// How long an idle browse session pod lives before the operator reaps it.
pub const SESSION_TTL_ENV: &str = "KOPIUR_UI_SESSION_TTL";

/// Default for [`SESSION_TTL_ENV`].
pub const DEFAULT_SESSION_TTL: &str = "15m";

/// How long `POST …/session` waits for the session pod to become ready before
/// giving up. Generous: the pod may have to pull the mover image.
pub const SESSION_READY_TIMEOUT_ENV: &str = "KOPIUR_UI_SESSION_READY_TIMEOUT";

/// Default for [`SESSION_READY_TIMEOUT_ENV`].
pub const DEFAULT_SESSION_READY_TIMEOUT: &str = "300s";

/// How long a file download may make **no progress** before it is abandoned.
///
/// Not a total-transfer budget — a legitimate multi-gigabyte restore takes far
/// longer than any fixed deadline. This bounds the *silence*: if neither the
/// session pod (a hung kopia, a wedged exec websocket) nor the browser (a closed
/// laptop, a half-open TCP connection) moves a byte for this long, the copy is
/// dropped. Nothing else bounds `GET …/file` — it is deliberately exempt from
/// the API's request timeout, because a real download outlives one — so without
/// this a single stalled transfer holds a `pods/exec` slot, an apiserver
/// websocket and a kopia process indefinitely.
pub const DOWNLOAD_CHUNK_TIMEOUT_ENV: &str = "KOPIUR_UI_DOWNLOAD_CHUNK_TIMEOUT";

/// Default for [`DOWNLOAD_CHUNK_TIMEOUT_ENV`].
pub const DEFAULT_DOWNLOAD_CHUNK_TIMEOUT: &str = "60s";

/// Cap on concurrent session-pod CREATIONS. Bounds how fast a burst of browse
/// clicks can ask the cluster for pods.
pub const MAX_SESSION_STARTS_ENV: &str = "KOPIUR_UI_MAX_SESSION_STARTS";

/// Default for [`MAX_SESSION_STARTS_ENV`].
pub const DEFAULT_MAX_SESSION_STARTS: usize = 4;

/// Cap on concurrent `pods/exec` calls ONE identity may have in flight.
pub const MAX_EXEC_PER_IDENTITY_ENV: &str = "KOPIUR_UI_MAX_EXEC_PER_IDENTITY";

/// Default for [`MAX_EXEC_PER_IDENTITY_ENV`].
pub const DEFAULT_MAX_EXEC_PER_IDENTITY: usize = 4;

/// Process-wide cap on concurrent `pods/exec` calls, so many identities cannot
/// each sit under the per-identity cap and jointly exhaust the process.
pub const MAX_EXEC_GLOBAL_ENV: &str = "KOPIUR_UI_MAX_EXEC_GLOBAL";

/// Default for [`MAX_EXEC_GLOBAL_ENV`].
pub const DEFAULT_MAX_EXEC_GLOBAL: usize = 64;

// --- resource bounds --------------------------------------------------------

/// Largest single file `GET …/file` will stream, in bytes. Checked before
/// streaming starts, so an oversized request is a 413 rather than a
/// half-gigabyte of wasted egress.
pub const MAX_DOWNLOAD_BYTES_ENV: &str = "KOPIUR_UI_MAX_DOWNLOAD_BYTES";

/// Default for [`MAX_DOWNLOAD_BYTES_ENV`]: 1 GiB.
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;

/// Largest kopia JSON manifest the UI will buffer from an exec, in bytes. A
/// directory listing with a million entries must fail as 422
/// `directory-too-large`, not as an OOM kill.
pub const MAX_MANIFEST_BYTES_ENV: &str = "KOPIUR_UI_MAX_MANIFEST_BYTES";

/// Default for [`MAX_MANIFEST_BYTES_ENV`]: 64 MiB.
pub const DEFAULT_MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

/// Largest `limit` the snapshot list endpoint accepts; a larger one is a 422
/// rather than a serialization of the whole fleet.
pub const SNAPSHOT_LIST_CAP_ENV: &str = "KOPIUR_UI_SNAPSHOT_LIST_CAP";

/// Default for [`SNAPSHOT_LIST_CAP_ENV`].
pub const DEFAULT_SNAPSHOT_LIST_CAP: usize = 5000;

/// How many per-identity impersonating `kube::Client`s to keep. Each entry holds
/// a connection pool, so this is a memory and socket bound, not just a cache size.
pub const CLIENT_CACHE_SIZE_ENV: &str = "KOPIUR_UI_CLIENT_CACHE_SIZE";

/// Default for [`CLIENT_CACHE_SIZE_ENV`].
pub const DEFAULT_CLIENT_CACHE_SIZE: usize = 256;

/// How long an idle cached client survives, so a departed user's impersonating
/// client does not linger indefinitely.
pub const CLIENT_CACHE_TTL_ENV: &str = "KOPIUR_UI_CLIENT_CACHE_TTL";

/// Default for [`CLIENT_CACHE_TTL_ENV`].
pub const DEFAULT_CLIENT_CACHE_TTL: &str = "10m";

/// How long a `SubjectAccessReview` answer is reused for an identity. Short by
/// design: a revoked RoleBinding must stop hiding behind the cache quickly.
pub const SAR_TTL_ENV: &str = "KOPIUR_UI_SAR_TTL";

/// Default for [`SAR_TTL_ENV`].
pub const DEFAULT_SAR_TTL: &str = "60s";

/// How many `SubjectAccessReview` answers to retain. The decision cache is keyed
/// by the whole identity, so without a bound a long-lived UI grows by one entry
/// per (user, groups, extras, verb, resource, namespace, name) ever seen — a
/// slow leak driven by how many people log in, not by how much they do.
pub const SAR_CACHE_SIZE_ENV: &str = "KOPIUR_UI_SAR_CACHE_SIZE";

/// Default for [`SAR_CACHE_SIZE_ENV`]. Generous: an entry is a few hundred bytes
/// and the point of the bound is to be finite, not tight.
pub const DEFAULT_SAR_CACHE_SIZE: usize = 4096;

// --- TLS / CORS -------------------------------------------------------------

/// PEM certificate chain for serving the app port over HTTPS. Optional: the
/// usual deployment terminates TLS at the proxy.
pub const TLS_CERT_ENV: &str = "KOPIUR_UI_TLS_CERT";

/// PEM private key matching [`TLS_CERT_ENV`]. Both or neither.
pub const TLS_KEY_ENV: &str = "KOPIUR_UI_TLS_KEY";

/// Comma-separated origins allowed to call `/api` cross-origin.
///
/// **Development only** — it exists so the Vite dev server on another port can
/// reach a locally-run backend. In production the SPA is same-origin, so leaving
/// this unset is what keeps the CSRF posture (`Sec-Fetch-Site`/`Origin` checks)
/// meaningful.
pub const CORS_ORIGINS_ENV: &str = "KOPIUR_UI_CORS_ORIGINS";

// --- fixed router values ----------------------------------------------------
//
// Not configurable, and here rather than in `lib.rs` so that every number and
// every header value the process is built from is in one file. Each one is a
// *safety* bound rather than a tuning knob: an operator who needs a different
// value has a problem these constants would only hide.
