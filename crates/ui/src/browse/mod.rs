//! Browsing a snapshot's contents: listing directories and downloading files out
//! of a running kopia session pod.
//!
//! Sessions are shared with `kubectl kopiur browse` — both go through
//! `kopiur_ops::browse` — so opening one in the UI while one is open on a
//! terminal does not start a second pod.
//!
//! # The split that matters: starting a session is a mutation
//!
//! A browse session is a `Job` that runs a pod holding the repository open. That
//! is a write to the cluster and a real cost, so it is a `POST` behind the CSRF
//! gate — never a side effect of a `GET`. [`tree`] and [`download`] therefore
//! *only ever use* a session that already exists: no live Job means 409
//! `session-required`, and the SPA turns that into a "start browsing" button the
//! human presses. Without that split, a crawler following links, a preloading
//! browser, or a cross-site `<img>` tag could each spin up mover pods.
//!
//! # Everything here runs as the caller
//!
//! Every apiserver call below — resolving the `Snapshot`, listing session `Job`s,
//! creating one, and above all `pods/exec` — is made with the impersonating
//! client for the request's identity. That is load-bearing beyond the usual
//! reason: `pods/exec` in a namespace is effectively read access to that
//! namespace's repository credentials, so it must be the *human's* RBAC that
//! permits it. The UI's own ServiceAccount cannot exec into anything.
//!
//! No handler here reads a `Secret`. The session Job names credential Secrets for
//! the kubelet to mount (`kopiur_ops::browse::resolve::session_creds` only
//! produces names); the backend CA bundle is a `ConfigMap`. When a
//! `ClusterRepository` keeps its Secret in another namespace, the Job names
//! what a backup's mover would load: the same-named Secret the user placed in
//! the session's namespace (self-managed), or, when the snapshot's run opted
//! into projection and the repository allows it, a copy the operator writes
//! beside it. Neither the console nor the person browsing reads or writes it.

use std::time::Duration;

use axum::Router;
use axum::extract::Query;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};

use crate::AppState;
use crate::api::problem::{ApiError, problem};
use crate::auth::mutation_guard;

mod capped;
mod contents;
pub mod download;
pub mod limited;
mod live;
mod problems;
pub mod session_pool;
mod sessions;

pub use capped::{Capped, CappedAccess, CappedSink};
pub use contents::{
    FileQuery, Page, TreeQuery, content_disposition, download_size, entry_view, list_at,
};
use contents::{download, tree};
pub use problems::{catalog_error, listing_error};
pub use sessions::RepositorySessionQuery;
use sessions::{create_session, end_repository_session, end_session, get_session};

/// Entries returned when the request names no `limit`.
///
/// A directory in a backup is routinely tens of thousands of entries; a page has
/// to be small enough that the SPA renders it without a virtual list and that
/// the JSON is not megabytes, and large enough that ordinary directories arrive
/// in one request.
pub const DEFAULT_TREE_LIMIT: usize = 500;

/// Largest `limit` the tree endpoint honours. A bigger one is clamped rather
/// than refused: the caller still gets a correct (paginated) answer, and
/// `DirListing.limit` reports what was actually applied.
pub const MAX_TREE_LIMIT: usize = 5000;

/// Shortest session TTL a caller may ask for.
///
/// A session that expires while the pod is still pulling its image is worse than
/// useless — the SPA would start one, watch it die, and start another.
const MIN_SESSION_TTL: Duration = Duration::from_secs(60);

/// The browse routes.
///
/// # How this must be mounted
///
/// **The paths here are ABSOLUTE**, so the caller `merge`s this router at the
/// **root** — `app.merge(browse::router())` — and never `nest("/api/v1", …)`s
/// it, which would produce `/api/v1/api/v1/…`. (The other `/api/v1` modules
/// register relative paths and *are* nested; the two sets are distinct literals
/// in one `matchit` tree, so there is no collision.)
///
/// **A merged router inherits nothing applied to a nest point.** Every shared
/// layer the API mounts on `/api/v1` — `identity_middleware` above all, plus the
/// security headers, the concurrency limit, and the request timeout — must
/// therefore be applied to the *merged whole*, or to this router explicitly.
/// Missing headers would be a quiet regression; a missing `identity_middleware`
/// is worse, because [`CurrentIdentity`] then fails at runtime with a 500 rather
/// than at compile time.
///
/// `GET …/file` is the one route that must stay outside a request timeout: a
/// legitimate multi-gigabyte restore outlives any fixed deadline. It bounds
/// itself with a progress watchdog instead ([`download::under_watchdog`]). It is
/// therefore **not** here — it lives in [`router_untimed`], which
/// [`crate::app`] merges back in *after* the timeout layer.
///
/// # Why `route_layer` for the CSRF gate
///
/// [`mutation_guard`] goes on with `route_layer` rather than `layer`: it then
/// runs only for a request that actually matched a route here, so an unmatched
/// path stays a 404 instead of being answered with a CSRF refusal that says
/// nothing true. The guard is a no-op for safe methods, so covering the whole
/// router is exactly equivalent to naming `POST`/`DELETE` — and it cannot be
/// forgotten when a route is added. (It *does* still run for a matched path with
/// an unserved method, so an un-marked `PUT …/session` is a 403 rather than a
/// 405. Cosmetic, and both are refusals.)
///
/// [`CurrentIdentity`]: crate::auth::CurrentIdentity
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/snapshots/{namespace}/{name}/session",
            get(get_session).post(create_session).delete(end_session),
        )
        .route(
            "/api/v1/repositories/{kind}/{name}/session",
            delete(end_repository_session),
        )
        .route("/api/v1/snapshots/{namespace}/{name}/tree", get(tree))
        .route_layer(middleware::from_fn(mutation_guard))
}

/// The one browse route that must not sit behind a request timeout.
///
/// Split out of [`router`] so [`crate::app`] can apply its `TimeoutLayer` to
/// everything else and then merge this back in. A fixed deadline is simply the
/// wrong bound for a download: a legitimate multi-gigabyte restore outlives any
/// value that would still be useful for an API call, and cutting one off at 30
/// seconds hands the browser a truncated file with a 200. The transfer bounds
/// itself on *progress* instead — `KOPIUR_UI_DOWNLOAD_CHUNK_TIMEOUT`, applied
/// per chunk by [`download::under_watchdog`] — which is the property that
/// actually matters: a stalled stream dies, a slow-but-moving one does not.
///
/// Everything else the API router layers on — the identity middleware above all,
/// plus the security headers, the body limit and the concurrency limit — must
/// still reach this route. See [`router`]'s notes on merging.
pub fn router_untimed() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/snapshots/{namespace}/{name}/file",
            // `get()` alone would also serve HEAD by running the handler and
            // discarding the body — two pod execs and an exec permit spent to
            // produce a `Content-Length` the caller already has from `…/tree`,
            // plus a spawned copy whose body is dropped instantly and which
            // therefore books a bogus incomplete-download count. The SPA never
            // sends HEAD, so it is refused rather than served expensively.
            get(download).head(head_not_allowed),
        )
        .route_layer(middleware::from_fn(mutation_guard))
}

/// `HEAD …/file` — refused, with `Allow: GET`. See [`router_untimed`].
async fn head_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, HeaderValue::from_static("GET"))],
    )
        .into_response()
}

// --- query shapes -----------------------------------------------------------

/// Deserialize a query string into `T`, as `application/problem+json` on failure.
///
/// Used instead of the `Query` extractor for two reasons. It keeps a malformed
/// query answering in the same problem shape as everything else, rather than
/// axum's default plain-text 400 that the SPA cannot parse. And it moves the
/// parse *into* the handler body, so a check that must come first — the
/// same-site navigation gate on `GET …/file` — actually does.
fn query_from<T: serde::de::DeserializeOwned>(uri: &Uri) -> Result<T, ApiError> {
    Query::<T>::try_from_uri(uri)
        .map(|Query(q)| q)
        .map_err(|e| {
            problem(
                400,
                "invalid",
                "The request's query parameters are not the shape this endpoint accepts.",
                e.to_string(),
                "check the parameter names and values; unknown parameters are refused",
            )
        })
}

#[cfg(test)]
mod tests;

/// Router wiring, exercised through the real `axum` stack.
///
/// Everything asserted here happens **before** any apiserver call, which is what
/// makes it testable with no cluster — and is also the point: the CSRF gate, the
/// navigation check, and path validation are the three refusals that must never
/// depend on being able to reach the cluster first.
#[cfg(test)]
mod router_tests;
