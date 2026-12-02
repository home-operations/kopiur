use super::*;
use http::header::HeaderValue;

#[test]
fn every_credential_header_is_removed_and_the_identity_headers_are_not() {
    let mut headers = HeaderMap::new();
    for name in STRIPPED_HEADERS {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static("secret"),
        );
    }
    headers.insert(
        HeaderName::from_static("x-forwarded-user"),
        HeaderValue::from_static("alice"),
    );
    headers.insert(
        HeaderName::from_static("x-kopiur-proxy-token"),
        HeaderValue::from_static("s3cr3t"),
    );

    strip_sensitive(&mut headers);

    for name in STRIPPED_HEADERS {
        assert!(headers.get(*name).is_none(), "{name} must be stripped");
    }
    assert!(
        headers.get("x-forwarded-user").is_some(),
        "the identity headers are this backend's input, not a credential to drop"
    );
    assert!(headers.get("x-kopiur-proxy-token").is_some());
}

#[test]
fn stripping_removes_every_value_of_a_repeated_header() {
    let mut headers = HeaderMap::new();
    headers.append(
        HeaderName::from_static("cookie"),
        HeaderValue::from_static("a=1"),
    );
    headers.append(
        HeaderName::from_static("cookie"),
        HeaderValue::from_static("b=2"),
    );

    strip_sensitive(&mut headers);

    assert_eq!(headers.get_all("cookie").iter().count(), 0);
}

#[test]
fn stripping_an_already_clean_request_is_a_no_op() {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-forwarded-user"),
        HeaderValue::from_static("alice"),
    );
    strip_sensitive(&mut headers);
    assert_eq!(headers.len(), 1);
}

#[test]
fn redaction_masks_attached_and_following_values() {
    let cases = [
        (
            "AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG",
            "AWS_SECRET_ACCESS_KEY=***",
        ),
        ("KOPIA_PASSWORD=hunter2", "KOPIA_PASSWORD=***"),
        ("--password hunter2", "--password ***"),
        ("KOPIA_PASSWORD: hunter2", "KOPIA_PASSWORD: ***"),
        ("token=abc123", "token=***"),
        ("api-key abc123", "api-key ***"),
        ("Bearer eyJhbGciOi", "Bearer ***"),
        ("AWS_CREDENTIAL_FILE=/tmp/x", "AWS_CREDENTIAL_FILE=***"),
        ("nothing to see here", "nothing to see here"),
        ("", ""),
    ];
    for (input, want) in cases {
        assert_eq!(redact_text(input), want, "redacting {input:?}");
    }
}

#[test]
fn redaction_preserves_the_surrounding_layout() {
    let log = "  time=12:00 msg=\"connect failed\"\n  AWS_ACCESS_KEY_ID=AKIA1234 \
                   --password hunter2\n";
    let redacted = redact_text(log);

    assert!(redacted.starts_with("  time=12:00"), "{redacted:?}");
    assert!(redacted.ends_with('\n'), "{redacted:?}");
    assert!(redacted.contains("AWS_ACCESS_KEY_ID=***"), "{redacted:?}");
    assert!(redacted.contains("--password ***"), "{redacted:?}");
    assert!(!redacted.contains("AKIA1234"), "{redacted:?}");
    assert!(!redacted.contains("hunter2"), "{redacted:?}");
    // The line structure survives, so the tail is still readable.
    assert_eq!(redacted.lines().count(), log.lines().count());
}

#[test]
fn the_marker_match_is_case_insensitive() {
    assert_eq!(redact_text("Secret=x"), "Secret=***");
    assert_eq!(redact_text("MyToken=x"), "MyToken=***");
    assert_eq!(redact_text("aws_thing=x"), "aws_thing=***");
}

#[test]
fn a_masked_value_is_never_itself_scanned_for_a_further_mask() {
    // `--password` masks the next token whole; that token must not then be
    // treated as a new flag and eat the one after it.
    assert_eq!(redact_text("--password key=1 keep"), "--password *** keep");
}
