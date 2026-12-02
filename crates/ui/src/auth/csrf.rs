//! The mutation gate.
//!
//! Every non-GET request must carry proof it came from the SPA rather than from
//! another origin's page: a custom `X-Kopiur-Request` header (which a
//! cross-origin form cannot set without triggering a preflight the UI does not
//! answer), a JSON `Content-Type` on bodies, and a same-origin
//! `Sec-Fetch-Site`/`Origin` whenever the browser sends one.
//!
//! The layering matters. `X-Kopiur-Request` is the load-bearing check, because it
//! is the one an attacker's page cannot satisfy at all: the three request shapes
//! a browser will send cross-origin without a preflight (a form post, an image,
//! a navigation) can set neither a custom header nor `application/json`. The
//! Fetch-Metadata and `Origin` checks are defence in depth — modern browsers send
//! them, older ones do not, and a check that fails open when a header is absent is
//! worth having only *alongside* one that never can.

use http::header::{CONTENT_TYPE, HOST, HeaderMap, HeaderValue, ORIGIN};

/// Header the SPA sets on every mutating request.
pub const REQUEST_HEADER: &str = "x-kopiur-request";

/// The only value [`REQUEST_HEADER`] may carry. A fixed value rather than "any
/// value" so the header is unmistakably deliberate.
pub const REQUEST_HEADER_VALUE: &str = "1";

/// The Fetch Metadata header browsers use to describe the request's origin
/// relationship.
pub const SEC_FETCH_SITE: &str = "sec-fetch-site";

/// The `Content-Type` a JSON body must declare, ignoring parameters.
const JSON_MEDIA_TYPE: &str = "application/json";

/// Why a mutating (or navigating) request was refused.
///
/// Separate from [`super::identity::AuthError`] because the two say different
/// things to a user: an `AuthError` means "we do not know who you are", a
/// `CsrfError` means "we know who you are, and this request did not come from the
/// kopiur UI".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CsrfError {
    /// The SPA's marker header was absent or carried the wrong value.
    #[error(
        "the request is missing the {REQUEST_HEADER}: {REQUEST_HEADER_VALUE} header the kopiur \
         UI sends. \
         Fix: use the kopiur UI; scripts must send {REQUEST_HEADER}: {REQUEST_HEADER_VALUE}"
    )]
    MissingRequestHeader,

    /// A request with a body declared something other than JSON.
    #[error(
        "the request body is {got:?}, not {JSON_MEDIA_TYPE}. \
         Fix: send the body as {JSON_MEDIA_TYPE}"
    )]
    WrongContentType {
        /// The `Content-Type` that was sent.
        got: String,
    },

    /// The browser said the request came from another site.
    #[error(
        "the browser reported this request as {sec_fetch_site:?}, so it did not come from the \
         kopiur UI. \
         Fix: make the change from the kopiur UI itself"
    )]
    CrossSite {
        /// The `Sec-Fetch-Site` value the browser sent.
        sec_fetch_site: String,
    },

    /// The `Origin` header names a different host than the request was sent to.
    #[error(
        "the request's Origin ({origin}) does not match its host ({host}). \
         Fix: use the UI at {host}; if a proxy rewrites Host, make it forward the \
         browser-visible host"
    )]
    OriginMismatch {
        /// The `Origin` the browser sent.
        origin: String,
        /// The `Host` the request was addressed to.
        host: String,
    },
}

/// Gate a mutating request.
///
/// `has_body` says whether the request carries a payload, and `authority` is the
/// request target's own authority — both are properties of the request framing
/// rather than of the headers, so [`super::mutation_guard`] supplies them.
///
/// `authority` matters because HTTP/2 has no `Host` header: the client sends
/// `:authority`, which hyper puts in the request URI. Without it, every h2 request
/// carrying an `Origin` would be refused as a mismatch against an absent host.
pub fn require_mutation_headers(
    headers: &HeaderMap,
    has_body: bool,
    authority: Option<&str>,
) -> Result<(), CsrfError> {
    if headers.get(REQUEST_HEADER).map(HeaderValue::as_bytes)
        != Some(REQUEST_HEADER_VALUE.as_bytes())
    {
        return Err(CsrfError::MissingRequestHeader);
    }
    if has_body {
        require_json_body(headers)?;
    }
    require_same_site(headers)?;
    require_matching_origin(headers, authority)
}

/// Gate a same-site navigation — the `GET …/file` download, which the browser
/// performs as a top-level navigation rather than as a `fetch`.
///
/// A download is a GET, so it carries neither a body nor the SPA's marker header;
/// `Sec-Fetch-Site` is all there is. Absent counts as allowed: a browser too old
/// to send Fetch Metadata must still be able to download a file, and the request
/// discloses nothing the caller could not read through the API anyway.
pub fn require_same_site_navigation(headers: &HeaderMap) -> Result<(), CsrfError> {
    require_same_site(headers)
}

/// `Sec-Fetch-Site`, when present, must say the request came from this origin
/// (`same-origin`) or from no page at all (`none` — a typed URL or a bookmark).
/// `same-site` is deliberately refused: a sibling subdomain is not the kopiur UI.
fn require_same_site(headers: &HeaderMap) -> Result<(), CsrfError> {
    let Some(value) = headers.get(SEC_FETCH_SITE) else {
        return Ok(());
    };
    let site = value.to_str().unwrap_or("<non-ascii>");
    if site == "same-origin" || site == "none" {
        Ok(())
    } else {
        Err(CsrfError::CrossSite {
            sec_fetch_site: site.to_string(),
        })
    }
}

/// `Origin`, when present, must name the host the request was addressed to.
///
/// Compared as scheme-stripped authority against the request's own host:
/// `Origin: https://kopiur.example` versus `kopiur.example`. The host comes from
/// the `Host` header when there is one, and otherwise from `authority` — HTTP/2
/// carries no `Host` at all, only the `:authority` pseudo-header, which hyper
/// surfaces on the request URI. If neither exists there is nothing to compare an
/// `Origin` against, and the request is refused rather than waved through.
fn require_matching_origin(headers: &HeaderMap, authority: Option<&str>) -> Result<(), CsrfError> {
    let Some(origin) = headers.get(ORIGIN) else {
        return Ok(());
    };
    let origin = origin.to_str().unwrap_or("<non-ascii>");
    // `Origin: null` is what a sandboxed frame or a redirected cross-origin
    // request sends. It matches no host, which is the point.
    let origin_host = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or(origin);
    let host = headers
        .get(HOST)
        .and_then(|h| h.to_str().ok())
        .or(authority)
        .unwrap_or_default();

    if !host.is_empty() && origin_host == host {
        Ok(())
    } else {
        Err(CsrfError::OriginMismatch {
            origin: origin.to_string(),
            host: host.to_string(),
        })
    }
}

/// A body must be JSON. Parameters (`; charset=utf-8`) are ignored, case is not
/// significant, and a missing `Content-Type` on a request that has a body is a
/// mismatch rather than a pass.
fn require_json_body(headers: &HeaderMap) -> Result<(), CsrfError> {
    let got = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let media_type = got.split(';').next().unwrap_or_default().trim();
    if media_type.eq_ignore_ascii_case(JSON_MEDIA_TYPE) {
        Ok(())
    } else {
        Err(CsrfError::WrongContentType {
            got: got.to_string(),
        })
    }
}

#[cfg(test)]
mod tests;
