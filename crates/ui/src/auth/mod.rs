//! Establishing who the caller is, and speaking to the apiserver as them.
//!
//! `kopiur-ui` authorizes nothing itself. It resolves an [`identity::Identity`]
//! from trusted proxy headers (or the configured anonymous identity), verifies
//! that the request really arrived through the proxy ([`proxy_secret`]), and then
//! issues every apiserver call *impersonating* that identity ([`impersonate`]) —
//! so RBAC is enforced exactly where it always was, in the apiserver, and a bug
//! in this crate cannot grant a permission the caller does not have.
//!
//! # The order in [`identity_middleware`] is the security argument
//!
//! 1. [`redact::strip_sensitive`] — the browser's `Cookie`/`Authorization` and
//!    any forwarded upstream token are removed *first*, so nothing downstream,
//!    including the tracing layer and every error path, can record one.
//! 2. [`proxy_secret::verify_proxy_secret`] — before the identity headers are
//!    read, not after. In header mode they are only meaningful coming from the
//!    proxy, and in a cluster anything that can reach the Service can set them.
//! 3. [`identity::extract_identity`] — the deny-list, the bounds, and the
//!    deliberate blindness to inbound `Impersonate-*`.
//! 4. The resolved identity goes into the request extensions, where
//!    [`CurrentIdentity`] is the only way to read it.

pub mod csrf;
pub mod identity;
pub mod impersonate;
pub mod proxy_secret;
pub mod redact;

use std::time::Duration;

use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{CONTENT_LENGTH, HeaderMap, TRANSFER_ENCODING};
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use kopiur_ui_model::identity::IdentitySource;

use crate::AppState;
use crate::api::problem::{ApiError, problem, request_path};
use crate::config::{AuthConfig, AuthMode, CacheLimits};

use self::identity::Identity;
use self::impersonate::ClientCache;

/// How the identity behind a response was established, published on the
/// **response** extensions.
///
/// The counter is recorded by [`crate::record_request`], which sits *outside*
/// [`identity_middleware`] so it can see the 401s and 403s that middleware
/// produces and so it can read the matched route template. That places it on the
/// wrong side of the request: `identity_middleware` moves the request (and the
/// [`Identity`] it inserted) into the inner service, so the source has to travel
/// back out on the response instead.
///
/// A newtype rather than a bare [`IdentitySource`] so nothing else in the crate
/// can put one in the same slot by accident.
#[derive(Debug, Clone)]
pub struct ServedAs(pub IdentitySource);

/// Everything the identity middleware needs at request time: the resolved
/// [`AuthConfig`] and the bounded per-identity impersonating client cache.
#[derive(Debug)]
pub struct AuthState {
    /// How a request's identity is established, and what may be impersonated.
    pub cfg: AuthConfig,
    /// One `kube::Client` per distinct caller, bounded and idle-expiring.
    pub clients: ClientCache,
    /// Whether `cfg` came from a resolved configuration or is the placeholder
    /// [`AuthState::unconfigured`] left. Private, and the reason there is no
    /// `Default`: a state nobody configured must refuse, not serve.
    wired: bool,
}

impl AuthState {
    /// Build the auth state from the resolved config and the base `kube::Config`
    /// (in-cluster, or inferred) that carries the UI's own ServiceAccount.
    pub fn new(cfg: AuthConfig, base: kube::Config, limits: CacheLimits) -> Self {
        let extra_keys = cfg.extra_keys.clone();
        Self {
            clients: ClientCache::new(base, limits, extra_keys),
            cfg,
            wired: true,
        }
    }

    /// A placeholder that **cannot serve**: every identity resolution returns
    /// [`identity::AuthError::NotWired`].
    ///
    /// `AppState` has to be constructible before `main` has resolved a
    /// configuration, and tests that never touch auth need *something* there.
    /// This is deliberately not a `Default` and deliberately not an anonymous
    /// identity: a placeholder that quietly resolved every caller to some
    /// invented user would be a fail-open — requests would be served, as a
    /// subject nobody chose, if a wiring change ever left it in place. Refusing
    /// with a 500 makes that mistake loud on the first request instead.
    pub fn unconfigured() -> Self {
        let mut state = Self::new(
            AuthConfig {
                mode: AuthMode::AnonymousOnly(crate::config::AnonymousIdentity {
                    user: "kopiur-ui-unconfigured".to_string(),
                    groups: Vec::new(),
                }),
                groups_separator: crate::config::DEFAULT_GROUPS_SEPARATOR.to_string(),
                groups_format: crate::config::GroupsFormat::Delimited,
                email_header: None,
                extra_keys: Vec::new(),
                allowed_groups: None,
                proxy_secret: None,
            },
            kube::Config::new(
                "http://127.0.0.1:1/"
                    .parse()
                    .expect("a literal URL parses as a Uri"),
            ),
            CacheLimits {
                size: crate::config::DEFAULT_CLIENT_CACHE_SIZE,
                ttl: Duration::from_secs(600),
            },
        );
        state.wired = false;
        state
    }

    /// The identity this request runs as, or the reason it has none.
    pub fn identify(&self, headers: &HeaderMap) -> Result<Identity, identity::AuthError> {
        if !self.wired {
            return Err(identity::AuthError::NotWired);
        }
        // Anonymous-only mode has no identity header to forge, so it has no trust
        // boundary to protect and `resolve()` never gives it a secret. Matched
        // exhaustively so a third mode cannot skip the check by accident.
        match &self.cfg.mode {
            AuthMode::Headers { .. } => {
                proxy_secret::verify_proxy_secret(headers, self.cfg.proxy_secret.as_deref())?;
            }
            AuthMode::AnonymousOnly(_) => {}
        }
        identity::extract_identity(headers, &self.cfg)
    }

    /// How this deployment establishes identity, for the
    /// `kopiur_ui_requests_total{identity_source}` label on a request that failed
    /// before an [`Identity`] existed — or that never reached a route at all, and
    /// so never reached this middleware.
    pub(crate) fn mode_source(&self) -> IdentitySource {
        match &self.cfg.mode {
            AuthMode::Headers { .. } => IdentitySource::TrustedHeaders,
            AuthMode::AnonymousOnly(_) => IdentitySource::Anonymous,
        }
    }
}

/// Resolve the caller's identity and publish it to the handlers.
///
/// Mounted with `axum::middleware::from_fn_with_state` over everything under
/// `/api`. A request that reaches a handler has an [`Identity`] in its
/// extensions; one that does not never reaches a handler at all.
pub async fn identity_middleware(
    State(app): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    redact::strip_sensitive(req.headers_mut());

    let identity = match app.auth.identify(req.headers()) {
        Ok(identity) => identity,
        Err(error) => {
            let mut response = ApiError::from(error)
                .with_instance(req.uri().path().to_string())
                .into_response();
            // No identity was resolved, so the honest label is how this
            // deployment *would* have resolved one. Publishing it here rather
            // than letting the metrics middleware guess keeps one answer.
            response
                .extensions_mut()
                .insert(ServedAs(app.auth.mode_source()));
            return response;
        }
    };

    // The proxy's shared secret has done its one job. It is a long-lived
    // credential for the trust boundary itself, so it must not survive into a
    // handler, a `TraceLayer`, or an error path — the same argument as
    // [`redact::STRIPPED_HEADERS`], applied after the check rather than before it.
    req.headers_mut().remove(proxy_secret::PROXY_TOKEN_HEADER);

    let source = identity.source.clone();
    tracing::debug!(
        user = %identity.user,
        groups = identity.groups.len(),
        source = ?source,
        path = %req.uri().path(),
        "request identified"
    );
    req.extensions_mut().insert(identity);

    let mut response = next.run(req).await;
    response.extensions_mut().insert(ServedAs(source));
    response
}

/// The caller, extracted from what [`identity_middleware`] put in the request.
///
/// Reading the identity only through this extractor is what keeps the
/// impersonation guarantee auditable: a handler cannot invent one, and cannot
/// read the headers it came from.
#[derive(Debug, Clone)]
pub struct CurrentIdentity(pub Identity);

impl FromRequestParts<AppState> for CurrentIdentity {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Identity>() {
            Some(identity) => Ok(Self(identity.clone())),
            // Only reachable if a route was mounted outside the middleware. It is
            // a wiring bug, not a caller error, and answering 500 rather than
            // falling back to *some* identity is the point: a handler must never
            // run as anyone it was not told to run as.
            None => Err(problem(
                500,
                "identity-missing",
                "kopiur-ui could not determine which identity to run this request as.",
                "This is a kopiur-ui bug.",
                "report it at https://github.com/home-operations/kopiur/issues with the URL \
                 you requested",
            )
            .with_instance(request_path(&parts.extensions, &parts.uri))),
        }
    }
}

/// Refuse a mutating request that did not come from the kopiur UI.
///
/// Mounted with `axum::middleware::from_fn` over the routers that write; see
/// [`csrf`] for why the marker header is the load-bearing check and the rest is
/// defence in depth.
///
/// Safe methods pass untouched. CSRF is about a request that *changes* something,
/// and a `GET` that a cross-site page triggers reads nothing back to it (the SPA's
/// responses are same-origin-only); gating them would break `GET …/file`, which
/// the browser performs as a navigation and which
/// [`csrf::require_same_site_navigation`] guards instead.
pub async fn mutation_guard(req: Request, next: Next) -> Response {
    if req.method().is_safe() {
        return next.run(req).await;
    }
    // HTTP/2 sends no `Host` header; hyper puts its `:authority` on the URI, so
    // the origin check needs both to have something to compare against.
    let authority = req.uri().authority().map(|a| a.as_str().to_string());
    if let Err(error) =
        csrf::require_mutation_headers(req.headers(), has_body(req.headers()), authority.as_deref())
    {
        return ApiError::from(error)
            // `request_path`, not `req.uri()`: this guard runs INSIDE the
            // `/api/v1` nest for `actions/`, where the prefix has been stripped.
            .with_instance(request_path(req.extensions(), req.uri()))
            .into_response();
    }
    next.run(req).await
}

/// Whether the request carries a payload whose `Content-Type` must be checked.
///
/// A declared `Content-Type` counts even without a length, because a body that is
/// mislabelled is exactly the case the check exists for; a chunked body has no
/// `Content-Length` at all.
fn has_body(headers: &HeaderMap) -> bool {
    if headers.contains_key(axum::http::header::CONTENT_TYPE) {
        return true;
    }
    if headers.contains_key(TRANSFER_ENCODING) {
        return true;
    }
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|len| len > 0)
}

#[cfg(test)]
mod tests;
