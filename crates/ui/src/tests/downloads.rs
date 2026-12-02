//! The browse download path: never compressed, and the exec-permit ordering.

use super::*;

#[test]
fn a_download_is_never_compressed() {
    use axum::http::HeaderMap;

    let predicate = compressible();
    let mut attachment = HeaderMap::new();
    attachment.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"holiday.tar\""),
    );
    attachment.insert(header::CONTENT_LENGTH, HeaderValue::from_static("40000000"));
    attachment.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );

    // A real body: tower-http's `SizeAbove` reads the body's size hint before
    // it reads `Content-Length`, so an empty body would be skipped for a
    // reason that has nothing to do with the rule under test.
    let response = |headers: HeaderMap| {
        let mut r = Response::new(Body::from(vec![b'x'; 4096]));
        *r.headers_mut() = headers;
        r
    };

    assert!(
        !predicate.should_compress(&response(attachment)),
        "compressing a download drops the Content-Length that makes a truncated \
             transfer visible to the browser",
    );

    let mut json = HeaderMap::new();
    json.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    json.insert(header::CONTENT_LENGTH, HeaderValue::from_static("40000"));
    assert!(
        predicate.should_compress(&response(json)),
        "everything else still compresses — the SPA bundle is the reason the layer exists",
    );
}

/// The compression exemption is keyed on `Content-Disposition: attachment`,
/// and the download route is what has to produce one. Nothing coupled the
/// two halves before: `a_download_is_never_compressed` hand-built the header,
/// so a change to how downloads are framed could have silently started
/// gzipping them — which drops the `Content-Length` the transfer commits and
/// with it the browser's only way to notice a truncated file.
#[test]
fn the_real_download_header_is_what_the_predicate_refuses() {
    use axum::http::HeaderMap;

    // Names that exercise every branch of `content_disposition`, including
    // the non-ASCII path and the fallback.
    for name in ["holiday.tar", "ål og æbler.txt", "", "a\"quote\".bin"] {
        let disposition = browse::content_disposition(name);
        let rendered = disposition
            .to_str()
            .expect("Content-Disposition must stay ASCII on the wire");
        assert!(
            rendered.trim_start().starts_with("attachment"),
            "every download must be framed as an attachment, got {rendered:?} for {name:?}",
        );

        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_DISPOSITION, disposition);
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("40000000"));
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );

        let mut response = Response::new(Body::from(vec![b'x'; 4096]));
        *response.headers_mut() = headers;
        assert!(
            !compressible().should_compress(&response),
            "the real download header must be the one the predicate refuses ({name:?})",
        );
    }
}

/// The browse exec permit is taken AFTER the session-readiness wait.
///
/// A deliberate ordering with no compile-time expression: what the permit
/// bounds is concurrent kopia processes and apiserver websockets, and a
/// request parked in `require_live_session` — up to
/// `KOPIUR_UI_SESSION_READY_TIMEOUT`, and on one snapshot behind the pool's
/// per-key single-flight lock — is neither. Taking it first let four idle
/// browser tabs spend a whole identity's exec budget while nothing was
/// running, and answered the fifth with a 429 that was not true.
///
/// Asserted against the source because the behavioural version needs a live
/// session pod. It lives here rather than in `browse` because it is a claim
/// about a crate-level invariant, next to the composition that makes the
/// rest of them.
#[test]
fn the_browse_exec_permit_is_taken_after_the_readiness_wait_and_before_the_exec() {
    let source = include_str!("../browse/contents.rs");
    let body = source
        .split("#[cfg(test)]")
        .next()
        .expect("the non-test half of browse/contents.rs");

    for handler in ["async fn tree(", "async fn download("] {
        let start = body
            .find(handler)
            .unwrap_or_else(|| panic!("{handler} must exist"));
        let rest = &body[start..];
        let end = rest.find("\n}\n").unwrap_or(rest.len());
        let function = &rest[..end];

        let wait = function
            .find("require_live_session(")
            .unwrap_or_else(|| panic!("{handler} must wait for a live session"));
        let permit = function
            .find(".exec_permit(")
            .unwrap_or_else(|| panic!("{handler} must take an exec permit"));
        let first_exec = function
            .find("CappedAccess::new")
            .unwrap_or_else(|| panic!("{handler} must open a capped access"));

        assert!(
            wait < permit,
            "{handler}: the exec permit must be taken AFTER the readiness wait, so a \
                 request that is merely waiting does not hold one",
        );
        assert!(
            permit < first_exec,
            "{handler}: the permit must still be held BEFORE anything reaches the \
                 session pod — that guarantee is what the cap is for",
        );
    }
}
