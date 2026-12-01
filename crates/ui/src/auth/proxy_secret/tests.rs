use super::*;
use http::header::{HeaderName, HeaderValue};

fn with_token(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static(PROXY_TOKEN_HEADER),
        HeaderValue::from_str(value).expect("test header value"),
    );
    headers
}

#[test]
fn no_configured_secret_accepts_every_request() {
    assert!(verify_proxy_secret(&HeaderMap::new(), None).is_ok());
    assert!(verify_proxy_secret(&with_token("anything"), None).is_ok());
}

#[test]
fn the_matching_secret_is_accepted() {
    assert!(verify_proxy_secret(&with_token("s3cr3t"), Some(b"s3cr3t")).is_ok());
}

#[test]
fn a_missing_token_is_distinguishable_from_a_wrong_one() {
    assert_eq!(
        verify_proxy_secret(&HeaderMap::new(), Some(b"s3cr3t")).unwrap_err(),
        AuthError::ProxySecretMissing
    );
    assert_eq!(
        verify_proxy_secret(&with_token("nope"), Some(b"s3cr3t")).unwrap_err(),
        AuthError::ProxySecretMismatch
    );
}

#[test]
fn a_matching_prefix_is_still_a_mismatch() {
    // The case a naive `starts_with`/truncating compare would let through.
    for wrong in ["s3cr3", "s3cr3t ", "s3cr3T", "", "s3cr3tt"] {
        assert_eq!(
            verify_proxy_secret(&with_token(wrong), Some(b"s3cr3t")).unwrap_err(),
            AuthError::ProxySecretMismatch,
            "{wrong:?} must not authenticate as s3cr3t"
        );
    }
}

#[test]
fn the_error_messages_say_what_to_do() {
    for err in [
        AuthError::ProxySecretMissing,
        AuthError::ProxySecretMismatch,
    ] {
        let text = err.to_string();
        assert!(text.contains("X-Kopiur-Proxy-Token"), "{text}");
        assert!(text.contains("Fix:"), "{text}");
    }
}
