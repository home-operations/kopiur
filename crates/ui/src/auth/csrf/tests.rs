use super::*;
use http::header::HeaderName;

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(
            HeaderName::try_from(*name).expect("test header name"),
            HeaderValue::from_str(value).expect("test header value"),
        );
    }
    map
}

/// The headers a well-behaved SPA request carries.
fn good() -> Vec<(&'static str, &'static str)> {
    vec![
        (REQUEST_HEADER, REQUEST_HEADER_VALUE),
        ("content-type", "application/json"),
        (SEC_FETCH_SITE, "same-origin"),
        ("origin", "https://kopiur.example"),
        ("host", "kopiur.example"),
    ]
}

fn without(name: &str) -> HeaderMap {
    headers(
        &good()
            .into_iter()
            .filter(|(n, _)| *n != name)
            .collect::<Vec<_>>(),
    )
}

fn with<'a>(name: &'a str, value: &'a str) -> HeaderMap {
    let mut pairs: Vec<(&'a str, &'a str)> =
        good().into_iter().filter(|(n, _)| *n != name).collect();
    pairs.push((name, value));
    headers(&pairs)
}

#[test]
fn the_spas_own_request_passes() {
    assert_eq!(
        require_mutation_headers(&headers(&good()), true, None),
        Ok(())
    );
}

#[test]
fn the_marker_header_is_required_and_must_carry_its_value() {
    assert_eq!(
        require_mutation_headers(&without(REQUEST_HEADER), true, None),
        Err(CsrfError::MissingRequestHeader)
    );
    assert_eq!(
        require_mutation_headers(&with(REQUEST_HEADER, "0"), true, None),
        Err(CsrfError::MissingRequestHeader)
    );
    assert_eq!(
        require_mutation_headers(&with(REQUEST_HEADER, "true"), true, None),
        Err(CsrfError::MissingRequestHeader)
    );
}

#[test]
fn a_body_must_be_json() {
    for got in [
        "application/x-www-form-urlencoded",
        "multipart/form-data; boundary=x",
        "text/plain",
    ] {
        assert_eq!(
            require_mutation_headers(&with("content-type", got), true, None),
            Err(CsrfError::WrongContentType {
                got: got.to_string()
            }),
            "{got} is a form content type a cross-origin page can send"
        );
    }
    assert_eq!(
        require_mutation_headers(&without("content-type"), true, None),
        Err(CsrfError::WrongContentType { got: String::new() })
    );
}

#[test]
fn json_parameters_and_casing_are_accepted() {
    for got in [
        "application/json; charset=utf-8",
        "Application/JSON",
        "application/json ",
    ] {
        assert_eq!(
            require_mutation_headers(&with("content-type", got), true, None),
            Ok(()),
            "{got} is JSON"
        );
    }
}

#[test]
fn a_bodyless_request_needs_no_content_type() {
    // DELETE /snapshots/{ns}/{name} sends no body.
    assert_eq!(
        require_mutation_headers(&without("content-type"), false, None),
        Ok(())
    );
}

#[test]
fn a_cross_site_fetch_is_refused_and_absent_metadata_is_allowed() {
    for site in ["cross-site", "same-site"] {
        assert_eq!(
            require_mutation_headers(&with(SEC_FETCH_SITE, site), true, None),
            Err(CsrfError::CrossSite {
                sec_fetch_site: site.to_string()
            })
        );
    }
    assert_eq!(
        require_mutation_headers(&with(SEC_FETCH_SITE, "none"), true, None),
        Ok(())
    );
    assert_eq!(
        require_mutation_headers(&without(SEC_FETCH_SITE), true, None),
        Ok(()),
        "a browser that sends no Fetch Metadata still has to pass the marker header"
    );
}

#[test]
fn a_foreign_origin_is_refused() {
    assert_eq!(
        require_mutation_headers(&with("origin", "https://evil.example"), true, None),
        Err(CsrfError::OriginMismatch {
            origin: "https://evil.example".to_string(),
            host: "kopiur.example".to_string(),
        })
    );
    assert_eq!(
        require_mutation_headers(&with("origin", "null"), true, None),
        Err(CsrfError::OriginMismatch {
            origin: "null".to_string(),
            host: "kopiur.example".to_string(),
        })
    );
}

#[test]
fn an_origin_matching_the_host_passes_over_either_scheme_and_port() {
    assert_eq!(
        require_mutation_headers(&with("origin", "http://kopiur.example"), true, None),
        Ok(())
    );
    let mut map = with("origin", "https://kopiur.example:8443");
    map.insert(HOST, HeaderValue::from_static("kopiur.example:8443"));
    assert_eq!(require_mutation_headers(&map, true, None), Ok(()));
}

#[test]
fn an_origin_with_neither_a_host_header_nor_an_authority_is_refused() {
    let mut map = without("host");
    map.insert(ORIGIN, HeaderValue::from_static("https://kopiur.example"));
    assert!(matches!(
        require_mutation_headers(&map, true, None),
        Err(CsrfError::OriginMismatch { .. })
    ));
}

#[test]
fn an_http2_request_matches_its_origin_against_the_uri_authority() {
    // HTTP/2 sends no Host header at all — the client sends :authority, which
    // hyper puts on the request URI. Without the fallback, every h2 request
    // carrying an Origin would be a false 403.
    let mut map = without("host");
    map.insert(ORIGIN, HeaderValue::from_static("https://kopiur.example"));

    assert_eq!(
        require_mutation_headers(&map, true, Some("kopiur.example")),
        Ok(())
    );
    assert_eq!(
        require_mutation_headers(&map, true, Some("evil.example")),
        Err(CsrfError::OriginMismatch {
            origin: "https://kopiur.example".to_string(),
            host: "evil.example".to_string(),
        })
    );
}

#[test]
fn a_host_header_wins_over_the_uri_authority() {
    // Both present: `Host` is what the browser addressed, so it is what the
    // Origin has to match.
    assert_eq!(
        require_mutation_headers(&headers(&good()), true, Some("elsewhere.example")),
        Ok(())
    );
}

#[test]
fn no_origin_header_at_all_passes() {
    assert_eq!(
        require_mutation_headers(&without("origin"), true, None),
        Ok(())
    );
}

#[test]
fn a_navigation_download_only_checks_fetch_metadata() {
    // No marker header, no content type — a top-level navigation has neither.
    for site in ["same-origin", "none"] {
        assert_eq!(
            require_same_site_navigation(&headers(&[(SEC_FETCH_SITE, site)])),
            Ok(())
        );
    }
    assert_eq!(require_same_site_navigation(&HeaderMap::new()), Ok(()));
    assert_eq!(
        require_same_site_navigation(&headers(&[(SEC_FETCH_SITE, "cross-site")])),
        Err(CsrfError::CrossSite {
            sec_fetch_site: "cross-site".to_string()
        })
    );
}

#[test]
fn every_refusal_says_what_to_do() {
    for err in [
        CsrfError::MissingRequestHeader,
        CsrfError::WrongContentType {
            got: "text/plain".to_string(),
        },
        CsrfError::CrossSite {
            sec_fetch_site: "cross-site".to_string(),
        },
        CsrfError::OriginMismatch {
            origin: "https://evil.example".to_string(),
            host: "kopiur.example".to_string(),
        },
    ] {
        assert!(err.to_string().contains("Fix:"), "{err}");
    }
}
