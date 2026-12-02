//! [`UiQuery`] and [`UiPath`]: the query and path extractors whose rejections
//! are problem documents rather than axum's plain-text default.

use axum::extract::{FromRequestParts, Path, Query};
use axum::http::request::Parts;

use crate::api::problem::{ApiError, problem, request_path};

use super::RepositoryKindPath;

/// A `Query<T>` whose rejection is an [`ApiError`].
///
/// axum's own `Query` rejects a malformed or incomplete query string with a
/// `text/plain` 400, *before* any handler runs — so the carefully-worded problem
/// a handler would have returned is unreachable for exactly the case it was
/// written for. `GET /api/v1/events?namespace=media&name=x` with no `kind` never
/// reached `events::incomplete_query`; it got two words of plain text.
///
/// That matters more here than it usually would: `crate::app` tells the SPA it
/// may switch on the content type to decide whether a body is an error, so a
/// `text/plain` 400 is a body the client cannot classify at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct UiQuery<T>(pub T);

impl<S, T> FromRequestParts<S> for UiQuery<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Self(value)),
            Err(rejection) => Err(problem(
                400,
                "invalid-query",
                "The query string on this request could not be read.",
                // axum's text names the offending parameter and what it wanted,
                // which is the whole diagnostic value here; wrapping it rather
                // than replacing it keeps that.
                format!("{rejection}"),
                "check the query parameters: one is missing or has the wrong type",
            )
            .with_instance(request_path(&parts.extensions, &parts.uri))),
        }
    }
}

/// A `Path<T>` whose rejection is an [`ApiError`]. See [`UiQuery`].
///
/// The case that made this necessary: `/repositories/{kind}` takes the kebab
/// `cluster-repository`, but `RepositorySummary.kind` hands the SPA
/// `ClusterRepository`. A client that round-trips the field it was given gets a
/// path rejection, and it got one as `text/plain`. (The segment itself is now
/// parsed tolerantly — see [`RepositoryKindPath`] — so that particular
/// round-trip resolves; a genuinely unknown kind still lands here.)
#[derive(Debug, Clone, Copy, Default)]
pub struct UiPath<T>(pub T);

impl<S, T> FromRequestParts<S> for UiPath<T>
where
    T: serde::de::DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(Self(value)),
            Err(rejection) => Err(problem(
                400,
                "invalid-path",
                "A path segment of this request could not be read.",
                format!("{rejection}"),
                format!(
                    "check the URL; the repository kind segment is one of {} (any case)",
                    RepositoryKindPath::accepted_spellings()
                ),
            )
            .with_instance(request_path(&parts.extensions, &parts.uri))),
        }
    }
}
