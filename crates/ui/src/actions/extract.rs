//! [`ApiJson`]: the JSON body extractor whose every rejection is a problem
//! document rather than axum's plain-text default.

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Request};

use crate::api::problem::{ApiError, problem, request_path};

/// [`axum::Json`], but a malformed body is an `application/problem+json` 400
/// instead of axum's plain-text rejection.
///
/// The point is the message: every request type is
/// `#[serde(deny_unknown_fields)]`, so a mistyped field name is a *rejection*
/// rather than a silently ignored option — and that is only useful if the caller
/// is told which field. serde's own message names it, so it is carried into
/// `what` verbatim rather than paraphrased.
///
/// Two rejections, not one. A body that exceeded axum's length limit is a 413
/// `body-too-large`, because "your request is malformed" is a false diagnosis
/// that sends the caller looking for a typo they do not have. Everything else is
/// the 400 above.
///
/// The remaining variants axum would status differently — `MissingJsonContentType`
/// is a 415 there — collapse into the 400 without losing anything, because
/// [`crate::auth::csrf`] already refuses a mutating request whose body is not
/// `application/json`, so they are unreachable behind the guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    axum::Json<T>: FromRequest<S, Rejection = JsonRejection>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        // `request_path`, not `req.uri()`: every mutating route is nested under
        // `/api/v1`, where the prefix has been stripped by the time this runs.
        let path = request_path(req.extensions(), req.uri());
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(rejected_body(&rejection).with_instance(path)),
        }
    }
}

/// Which problem one [`JsonRejection`] becomes.
///
/// `JsonRejection` is `#[non_exhaustive]`, so this cannot be an exhaustive match
/// — the `_` arm is the compiler's requirement, not a shortcut. Everything the
/// wildcard catches is a body kopiur-ui could not read, which is what
/// `invalid-body` says.
fn rejected_body(rejection: &JsonRejection) -> ApiError {
    match rejection {
        // axum's own body-length limit tripped. The body was never parsed, so
        // serde has nothing to say about it and `body_text()` is about the
        // length rather than the content.
        JsonRejection::BytesRejection(_) => body_too_large(rejection.body_text()),
        _ => invalid_body(rejection.body_text()),
    }
}

/// The 400 every rejected body — malformed JSON, an unknown field, a wrong type,
/// or a field combination the CRD cannot express — is answered with.
pub(super) fn invalid_body(detail: impl Into<String>) -> ApiError {
    problem(
        400,
        "invalid-body",
        format!("kopiur-ui could not read the request: {}", detail.into()),
        "Nothing was created or changed.",
        "correct the request and try again, or reload the page",
    )
}

/// The 413 for a body that exceeded the server's length limit.
///
/// Distinct from [`invalid_body`] because the remediation is the opposite one:
/// nothing about the request's *shape* is wrong, so telling the caller to fix
/// their JSON would send them hunting for a defect that is not there.
fn body_too_large(detail: impl Into<String>) -> ApiError {
    problem(
        413,
        "body-too-large",
        format!(
            "kopiur-ui refused the request because its body is too large: {}",
            detail.into()
        ),
        "Nothing was created or changed.",
        "send only the fields the action needs, or split a long list across requests",
    )
}

// --- shared plumbing --------------------------------------------------------
