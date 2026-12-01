//! Turning failures into `application/problem+json`.
//!
//! Every endpoint answers errors with one shape — [`kopiur_ui_model::problem::Problem`]
//! — carrying kopiur's what/why/fix triple, so the SPA can render a remediation
//! instead of a bare status code.
//!
//! # Why a newtype
//!
//! `Problem` lives in `kopiur-ui-model`, which is deliberately free of `axum` (the
//! SPA's type generator reads it), so `IntoResponse` cannot be implemented on it
//! here. [`ApiError`] is that implementation's home and nothing more; the wire
//! shape is still exactly `Problem`.
//!
//! # Where the text comes from
//!
//! [`kopiur_ops::OpsError`] messages already follow the repo's what/why/fix rule,
//! and they are text-tested in `crates/ops`. Rather than write a second set of
//! sentences that would drift from the CLI's, this module *splits* the existing
//! message into the three wire fields. The status code, however, is never guessed:
//! it comes from an exhaustive `match` over [`OpsErrorKind`], so a new failure
//! class cannot reach a browser without someone choosing what it means over HTTP.
//!
//! Two remediations are rewritten rather than reused, because the CLI's wording
//! names flags a browser has no way to pass.

use axum::body::Body;
use axum::extract::OriginalUri;
use axum::http::{Extensions, HeaderValue, Response, StatusCode, Uri, header};
use axum::response::IntoResponse;

use kopiur_ops::error::{OpsError, OpsErrorKind, ProjectionBlock};
use kopiur_ui_model::problem::Problem;

use crate::auth::csrf::CsrfError;
use crate::auth::identity::AuthError;
use crate::auth::impersonate::ClientBuildError;

/// Prefix of every `Problem.type` kopiur-ui emits. A URN rather than an `https:`
/// URL because the SPA switches on it and nothing dereferences it — a URL would
/// promise a page that has to exist forever.
pub const PROBLEM_TYPE_PREFIX: &str = "urn:kopiur:problem:";

/// The `WWW-Authenticate` challenge on a 401.
///
/// Named after the trust boundary rather than a real HTTP auth scheme: kopiur-ui
/// authenticates nobody itself, so the only honest answer to "how do I
/// authenticate" is "come back through the proxy". A bare `Basic` challenge would
/// make browsers pop a credential dialog that can never succeed.
pub const PROXY_CHALLENGE: &str = "Kopiur-Proxy";

/// The path the CALLER asked for, for a problem's `instance`.
///
/// `uri` alone is not it. axum's `nest` rewrites the URI it hands the inner
/// router, so anything mounted under `/api/v1` sees `/actions/suspend` where the
/// browser asked for `/api/v1/actions/suspend` — and an `instance` naming a path
/// the caller never requested is worse than none: it sends whoever reads the
/// error hunting for an endpoint that does not exist. `OriginalUri` is what
/// `nest` leaves in the extensions for exactly this; the fallback covers a
/// router that was never nested, where the two are the same string.
///
/// Takes the two pieces rather than a `Parts` or a `Request` so it serves both:
/// an extractor has `Parts`, a middleware has a whole `Request`, and neither
/// should have to take the other apart to ask this question.
pub fn request_path(extensions: &Extensions, uri: &Uri) -> String {
    extensions.get::<OriginalUri>().map_or_else(
        || uri.path().to_string(),
        |original| original.path().to_string(),
    )
}

/// An error rendered as `application/problem+json`.
///
/// The payload is **boxed**. A [`Problem`] is six owned `String`s, two
/// `Option<String>`s and a `u16` — around 200 bytes — and every handler in this
/// crate returns `Result<T, ApiError>`, so an unboxed payload makes the *success*
/// path of every endpoint carry the error's size on the stack. That is what
/// `clippy::result_large_err` objects to, and boxing here fixes it once for the
/// whole crate rather than scattering an `allow` across thirteen modules. The
/// wire shape is unchanged: `Box<Problem>` serializes exactly as `Problem`.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError(pub Box<Problem>);

impl ApiError {
    /// The status this problem will be sent with.
    pub fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.0.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// Replace the generated `detail` with a more specific one.
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.0.detail = detail.into();
        self
    }

    /// Record the apiserver's `Status.reason`, so the SPA can tell an RBAC denial
    /// from a missing object without parsing prose.
    #[must_use]
    pub fn with_kube_reason(mut self, reason: impl Into<String>) -> Self {
        self.0.kube_reason = Some(reason.into());
        self
    }

    /// Record which request produced this problem.
    #[must_use]
    pub fn with_instance(mut self, instance: impl Into<String>) -> Self {
        self.0.instance = Some(instance.into());
        self
    }
}

/// Build a problem from its parts.
///
/// `kind` is the kebab-case class name that becomes
/// `urn:kopiur:problem:<kind>`; the human-readable `title` is derived from it so
/// the two can never disagree.
pub fn problem(
    status: u16,
    kind: &str,
    what: impl Into<String>,
    why: impl Into<String>,
    fix: impl Into<String>,
) -> ApiError {
    let what = what.into();
    let why = why.into();
    ApiError(Box::new(Problem {
        r#type: format!("{PROBLEM_TYPE_PREFIX}{kind}"),
        title: title_for(kind),
        status,
        detail: join_detail(&what, &why),
        what,
        why,
        fix: fix.into(),
        instance: None,
        kube_reason: None,
    }))
}

/// Turn `kind-not-installed` into `Kind not installed`.
fn title_for(kind: &str) -> String {
    let spaced = kind.replace('-', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => spaced,
    }
}

/// `detail` is the whole story in one string, for clients (and log lines) that
/// read only the RFC-standard members.
fn join_detail(what: &str, why: &str) -> String {
    if why.is_empty() {
        what.to_string()
    } else {
        format!("{what} {why}")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response<Body> {
        let status = self.status();
        let body = serde_json::to_vec(&self.0).unwrap_or_else(|e| {
            // A `Problem` is plain owned strings, so this is unreachable; degrade
            // to a valid problem document rather than panicking inside a handler.
            tracing::error!(error = %e, "failed to serialize a Problem response");
            br#"{"type":"urn:kopiur:problem:internal","title":"Internal","status":500,"detail":"the error response could not be serialized","what":"kopiur-ui failed while reporting another failure.","why":"This is a kopiur-ui bug.","fix":"Report it at https://github.com/home-operations/kopiur/issues with the UI's logs."}"#.to_vec()
        });

        let mut response = Response::new(Body::from(body));
        *response.status_mut() = status;
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        // An error is never a cacheable answer: a 403 held in a shared cache
        // outlives the RoleBinding that fixes it.
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if status == StatusCode::UNAUTHORIZED {
            headers.insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static(PROXY_CHALLENGE),
            );
        }
        response
    }
}

// --- kopiur_ops -------------------------------------------------------------

/// What one [`OpsErrorKind`] means over HTTP.
struct KindMapping {
    status: u16,
    /// The kebab-case class name, which becomes the `type` URN.
    kind: &'static str,
    /// `why` for a message that carries no second clause of its own.
    why: &'static str,
    /// `fix` for a message with no `Fix:` of its own.
    fix: &'static str,
    /// When set, this remediation replaces whatever the message said — used where
    /// the shared `OpsError` text names a CLI flag a browser cannot send.
    force_fix: bool,
}

/// Map a failure class onto its HTTP meaning.
///
/// Exhaustive by construction: adding an [`OpsErrorKind`] fails to compile until
/// someone decides what status a browser should see.
fn mapping(kind: OpsErrorKind) -> KindMapping {
    match kind {
        OpsErrorKind::Forbidden => KindMapping {
            status: 403,
            kind: "forbidden",
            why: "The API server refused the request for your identity.",
            // The shared message tells a CLI user to change kubeconfig, which a
            // browser cannot do. The UI's answer is always an RBAC binding.
            fix: "ask a cluster admin to bind kopiur-ui-user, kopiur-ui-editor or \
                  kopiur-ui-viewer to your user or group",
            force_fix: true,
        },
        OpsErrorKind::NotFound => KindMapping {
            status: 404,
            kind: "not-found",
            why: "It does not exist, or it was deleted after the page loaded.",
            fix: "reload the page, or check the namespace and name",
            force_fix: false,
        },
        OpsErrorKind::KindNotInstalled => KindMapping {
            status: 503,
            kind: "kind-not-installed",
            why: "The kopiur CRDs are missing or older than the UI.",
            fix: "install or upgrade kopiur to the same release as the UI",
            force_fix: false,
        },
        OpsErrorKind::Admission => KindMapping {
            status: 422,
            kind: "admission",
            why: "An admission webhook rejected the object.",
            fix: "correct the values named in the message and try again",
            force_fix: false,
        },
        OpsErrorKind::Invalid => KindMapping {
            status: 400,
            kind: "invalid",
            why: "The cluster cannot satisfy this request.",
            fix: "correct the request and try again",
            force_fix: false,
        },
        OpsErrorKind::Conflict => KindMapping {
            status: 409,
            kind: "conflict",
            why: "The request conflicts with the cluster's current state.",
            fix: "resolve the conflict, then try again",
            force_fix: false,
        },
        OpsErrorKind::Timeout => KindMapping {
            status: 504,
            kind: "timeout",
            why: "The wait timed out. The work may still be running.",
            fix: "reload the page in a moment",
            force_fix: false,
        },
        OpsErrorKind::Upstream => KindMapping {
            status: 502,
            kind: "upstream",
            why: "The API server, a session pod, or kopia failed or was unreachable.",
            fix: "retry; if it persists, check the kopiur controller's logs",
            force_fix: false,
        },
        OpsErrorKind::Internal => KindMapping {
            status: 500,
            kind: "internal",
            why: "This is a kopiur bug.",
            fix: "report it at https://github.com/home-operations/kopiur/issues with the UI's logs",
            force_fix: false,
        },
    }
}

impl From<OpsError> for ApiError {
    fn from(error: OpsError) -> Self {
        let map = mapping(error.kind());
        let detail = error.to_string();
        let (head, message_fix) = split_fix(&detail);
        let (what, why) = split_what_why(head, map.why);

        let fix = match ui_fix(&error) {
            Some(rewritten) => rewritten.to_string(),
            None if map.force_fix => map.fix.to_string(),
            None => message_fix.unwrap_or(map.fix).to_string(),
        };

        let mut api = problem(map.status, map.kind, what, why, fix).with_detail(detail);
        if let Some(reason) = kube_reason(&error) {
            api = api.with_kube_reason(reason);
        }
        api
    }
}

/// Remediations the shared `OpsError` text words for the CLI and the UI must
/// word for a browser.
///
/// Only these: every other `Fix:` in `kopiur_ops` is already UI-safe, and
/// duplicating them here is how they would drift.
/// Exhaustive over `OpsError` — no `_` arm — so a new variant whose CLI message
/// names a flag must be classified here before it compiles.
fn ui_fix(error: &OpsError) -> Option<&'static str> {
    match error {
        OpsError::UnknownPolicyRepository { .. } => {
            Some("choose one of the policy's repositories in the request")
        }
        // Names the field that actually resolves it. The CLI text says
        // `--kind`, and the earlier UI wording ("specify the replication kind")
        // was unsatisfiable until `ReplicationRunBody` grew a `kind`.
        OpsError::AmbiguousTarget { .. } => Some(
            "set `kind` in the request body to `RepositoryReplication` or `SnapshotReplication`",
        ),
        // The CLI text ends "or use --local", which a browser has no way to do.
        // The console names the setting that lets the operator copy the Secret.
        OpsError::CredsOutsideSessionNamespace { blocked_by, .. } => Some(match blocked_by {
            ProjectionBlock::OwnerNotAllowed { .. } => {
                "set `spec.credentialProjection.allowed: true` on the ClusterRepository, so the \
                 operator copies its credentials for the session as it does for backups"
            }
            ProjectionBlock::ConsumerNotOptedIn { .. } => {
                "set `spec.credentialProjection.enabled: true` on the SnapshotPolicy; snapshots \
                 it takes after that can be browsed"
            }
            ProjectionBlock::NotAClusterRepository => {
                "keep the Repository and its credential Secret in the snapshot's namespace"
            }
            ProjectionBlock::CentralExecution { .. } => {
                "move the credential Secret into the operator namespace and point the \
                 ClusterRepository at it there"
            }
        }),

        OpsError::SelectorMatchedNothing { .. }
        | OpsError::Forbidden { .. }
        | OpsError::KindNotInstalled { .. }
        | OpsError::NotFound { .. }
        | OpsError::Api { .. }
        | OpsError::AdmissionDenied { .. }
        | OpsError::WaitTimeout { .. }
        | OpsError::GoneWhileWaiting { .. }
        | OpsError::RepoOutsideSessionNamespace { .. }
        | OpsError::MoverImageUnresolvable { .. }
        | OpsError::OperatorNamespaceUnresolvable { .. }
        | OpsError::CaBundleUnresolvable { .. }
        | OpsError::NotADirectory { .. }
        | OpsError::Serialization { .. }
        | OpsError::SnapshotNotBrowsable { .. }
        | OpsError::RepositoryUnderivable { .. }
        | OpsError::ClusterRepoSecretNamespaceMissing { .. }
        | OpsError::SessionPodFailed { .. }
        | OpsError::SessionCredsMissing { .. }
        | OpsError::SessionCredsRefused { .. }
        | OpsError::SessionNotReady { .. }
        | OpsError::SessionExec { .. }
        | OpsError::InvalidPath { .. }
        | OpsError::PathNotFound { .. }
        | OpsError::IsADirectory { .. }
        | OpsError::NotAFile { .. }
        | OpsError::SnapshotMissingInRepo { .. }
        | OpsError::UnexpectedKopiaOutput { .. }
        | OpsError::StreamIo { .. } => None,
    }
}

/// The apiserver's `Status.reason`, when the failure came from it.
///
/// Exhaustive over `OpsError` for the same reason as [`ui_fix`]: a new variant
/// that wraps a `kube::Error` should surface its reason, and a `_` arm would let
/// it slip through silently.
fn kube_reason(error: &OpsError) -> Option<String> {
    let source = match error {
        OpsError::Forbidden { source, .. }
        | OpsError::KindNotInstalled { source, .. }
        | OpsError::Api { source, .. } => source,

        OpsError::SelectorMatchedNothing { .. }
        | OpsError::UnknownPolicyRepository { .. }
        | OpsError::NotFound { .. }
        | OpsError::AdmissionDenied { .. }
        | OpsError::WaitTimeout { .. }
        | OpsError::GoneWhileWaiting { .. }
        | OpsError::AmbiguousTarget { .. }
        | OpsError::RepoOutsideSessionNamespace { .. }
        | OpsError::MoverImageUnresolvable { .. }
        | OpsError::OperatorNamespaceUnresolvable { .. }
        | OpsError::CaBundleUnresolvable { .. }
        | OpsError::NotADirectory { .. }
        | OpsError::Serialization { .. }
        | OpsError::SnapshotNotBrowsable { .. }
        | OpsError::RepositoryUnderivable { .. }
        | OpsError::CredsOutsideSessionNamespace { .. }
        | OpsError::ClusterRepoSecretNamespaceMissing { .. }
        | OpsError::SessionPodFailed { .. }
        | OpsError::SessionCredsMissing { .. }
        | OpsError::SessionCredsRefused { .. }
        | OpsError::SessionNotReady { .. }
        | OpsError::SessionExec { .. }
        | OpsError::InvalidPath { .. }
        | OpsError::PathNotFound { .. }
        | OpsError::IsADirectory { .. }
        | OpsError::NotAFile { .. }
        | OpsError::SnapshotMissingInRepo { .. }
        | OpsError::UnexpectedKopiaOutput { .. }
        | OpsError::StreamIo { .. } => return None,
    };
    match source.as_ref() {
        kube::Error::Api(status) if !status.reason.is_empty() => Some(status.reason.clone()),
        _other => None,
    }
}

/// Split a message's `Fix: …` tail off the rest.
///
/// The repo's message discipline puts the remediation last and introduces it with
/// exactly `Fix: `, so the first occurrence is the boundary. The trailing `.`/`,`
/// left on the head is trimmed so the two halves read as sentences on their own.
fn split_fix(detail: &str) -> (&str, Option<&str>) {
    match detail.find("Fix: ") {
        Some(at) => (
            detail[..at].trim().trim_end_matches(['.', ',']).trim(),
            Some(detail[at + "Fix: ".len()..].trim()),
        ),
        None => (detail.trim(), None),
    }
}

/// Split the non-remediation part of a message into what happened and why.
///
/// Two shapes cover every `OpsError`: a leading clause and a colon
/// (`forbidden: cannot list repositories …`), or two sentences. Anything else
/// keeps the whole text as `what` and takes `why` from the failure's class — a
/// wrong split is worse than none, because the SPA renders the two separately.
fn split_what_why<'a>(head: &'a str, kind_why: &'a str) -> (&'a str, &'a str) {
    if let Some((what, why)) = head.split_once(": ")
        && reads_as_a_clause(what)
        && !why.trim().is_empty()
    {
        return (what.trim(), why.trim());
    }
    if let Some((what, why)) = head.split_once(". ")
        && !why.trim().is_empty()
    {
        // `split_once` ate the full stop; the sentence keeps it.
        return (head[..what.len() + 1].trim(), why.trim());
    }
    (head, kind_why)
}

/// Whether the text before a colon is a short opening clause rather than a whole
/// paragraph that merely happens to contain one.
fn reads_as_a_clause(text: &str) -> bool {
    !text.is_empty() && text.len() <= 80 && !text.contains(". ")
}

// --- auth -------------------------------------------------------------------

impl From<AuthError> for ApiError {
    fn from(error: AuthError) -> Self {
        // The two proxy-secret variants deliberately share one detail as well as
        // one problem type: telling a caller *which* of "no token" and "wrong
        // token" it was hands them a probe for whether a secret is configured.
        let detail = match &error {
            AuthError::ProxySecretMissing | AuthError::ProxySecretMismatch => {
                "the request did not come through the trusted proxy".to_string()
            }
            other => other.to_string(),
        };
        let api = match &error {
            AuthError::NoIdentity { expected_header } => problem(
                401,
                "no-identity",
                "kopiur-ui could not tell who you are.",
                "The request carried no trusted identity.",
                match expected_header {
                    Some(header) => format!(
                        "open the UI through the authenticating proxy, which must set the \
                         {header} header"
                    ),
                    None => "open the UI through the authenticating proxy".to_string(),
                },
            ),
            AuthError::InvalidHeaderValue { header, reason } => problem(
                400,
                "invalid-header-value",
                format!("The {header} header is not a usable identity."),
                format!("{reason}."),
                format!("fix what the authenticating proxy puts in {header}"),
            ),
            AuthError::MalformedGroupsHeader {
                header,
                format,
                reason,
            } => problem(
                400,
                "invalid-header-value",
                format!("The {header} header could not be read as a {format} groups list."),
                format!("{reason}."),
                "set ui.auth.groupsFormat to the encoding your proxy sends: delimited for \
                 oauth2-proxy, base64Json for Envoy Gateway claimToHeaders, json for a plain \
                 JSON array",
            ),
            AuthError::ForbiddenPrincipal { principal, why } => problem(
                403,
                "forbidden-principal",
                format!("kopiur-ui refuses to act as {principal}."),
                format!("{why}."),
                "have the proxy send your real user and groups, and bind kopiur-ui-user to them",
            ),
            AuthError::TooManyGroups { count, max } => problem(
                400,
                "too-many-groups",
                format!("The request asserted {count} groups."),
                format!("kopiur-ui accepts at most {max}."),
                "send fewer groups from the proxy, or set KOPIUR_UI_ALLOWED_GROUPS to the \
                 groups that grant kopiur access",
            ),
            AuthError::ProxySecretMissing | AuthError::ProxySecretMismatch => problem(
                401,
                "proxy-secret",
                "This request did not come through the trusted proxy.",
                "Its X-Kopiur-Proxy-Token was missing or wrong.",
                "open the UI through its proxy; if you run the proxy, give it and kopiur-ui \
                 the same Secret",
            ),
            AuthError::NotWired => problem(
                500,
                "not-wired",
                "kopiur-ui was started without wiring its authentication state.",
                "It cannot tell who any caller is, so it refuses every request.",
                "this is a kopiur-ui bug; report it at \
                 https://github.com/home-operations/kopiur/issues",
            ),
        };
        api.with_detail(detail)
    }
}

impl From<ClientBuildError> for ApiError {
    fn from(error: ClientBuildError) -> Self {
        let detail = error.to_string();
        let api = match &error {
            ClientBuildError::InvalidIdentity(inner) => problem(
                500,
                "client-build",
                "kopiur-ui could not build a Kubernetes client for this caller's identity.",
                format!(
                    "The caller's {} is not a valid impersonation header, so the request was \
                     refused rather than run as the UI's ServiceAccount.",
                    inner.what
                ),
                "this is a bug in kopiur-ui; report it at \
                 https://github.com/home-operations/kopiur/issues",
            ),
            ClientBuildError::Kube(_) => problem(
                500,
                "client-build",
                "kopiur-ui could not build a Kubernetes client from its own configuration.",
                "Its TLS, proxy, or cluster URL settings are not usable.",
                "check the UI's ServiceAccount token mount and any KUBECONFIG or proxy \
                 settings, then restart it",
            ),
        };
        api.with_detail(detail)
    }
}

impl From<CsrfError> for ApiError {
    fn from(error: CsrfError) -> Self {
        let detail = error.to_string();
        // Same discipline as the `OpsError` path: the remediation belongs in
        // `fix`, so it must not be repeated inside `why`.
        let (why, _) = split_fix(&detail);
        problem(
            403,
            "csrf",
            "kopiur-ui refused a change that did not come from its own pages.",
            why,
            match &error {
                CsrfError::MissingRequestHeader => {
                    "use the kopiur UI; scripts must send X-Kopiur-Request: 1"
                }
                CsrfError::WrongContentType { .. } => "send the request body as application/json",
                CsrfError::CrossSite { .. } | CsrfError::OriginMismatch { .. } => {
                    "make the change from the kopiur UI itself"
                }
            },
        )
        .with_detail(error.to_string())
    }
}

#[cfg(test)]
mod tests;
