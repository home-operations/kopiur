//! Downloads: derived filenames, the capped sink, and refusing a download that cannot be promised.

use super::*;

// --- content disposition ------------------------------------------------

fn disposition(name: &str) -> String {
    content_disposition(name)
        .to_str()
        .expect("ascii header")
        .to_string()
}

#[test]
fn a_download_filename_is_derived_never_echoed() {
    assert_eq!(
        disposition("a b.txt"),
        "attachment; filename*=UTF-8''a%20b.txt",
        "a space must be encoded, not quoted"
    );

    // Traversal: only the basename ever reaches the browser.
    assert_eq!(disposition("../evil"), "attachment; filename*=UTF-8''evil");
    assert_eq!(
        disposition("../../etc/passwd"),
        "attachment; filename*=UTF-8''passwd"
    );

    // A quote cannot end the quoted form some clients still parse.
    assert_eq!(disposition("q\"uote"), "attachment; filename*=UTF-8''quote");

    // Non-ASCII is percent-encoded per byte of its UTF-8 encoding.
    assert_eq!(
        disposition("ü.txt"),
        "attachment; filename*=UTF-8''%C3%BC.txt"
    );
    assert_eq!(
        disposition("日本語.bin"),
        "attachment; filename*=UTF-8''%E6%97%A5%E6%9C%AC%E8%AA%9E.bin"
    );

    // Header injection: CR/LF (and every other control char) are dropped, so
    // the value stays one header.
    let injected = disposition("a\r\nSet-Cookie: x=1\u{0}.txt");
    assert!(
        !injected.contains('\r') && !injected.contains('\n'),
        "{injected}"
    );
    assert_eq!(
        injected,
        "attachment; filename*=UTF-8''aSet-Cookie%3A%20x%3D1.txt"
    );

    // `;` and `%` cannot introduce another parameter or a bogus escape.
    assert_eq!(
        disposition("a;b%2e.txt"),
        "attachment; filename*=UTF-8''a%3Bb%252e.txt"
    );

    // Nothing usable left → a name, never an empty one the browser would
    // replace with the request path.
    for empty in ["", "   ", "\r\n", "..", ".", "dir/"] {
        assert_eq!(
            disposition(empty),
            "attachment; filename*=UTF-8''download",
            "{empty:?}"
        );
    }
}

// --- capped sink --------------------------------------------------------

#[tokio::test]
async fn the_capped_sink_accepts_up_to_the_cap_and_then_refuses() {
    let mut sink = CappedSink::new(Vec::new(), 8);
    sink.write_all(b"12345678").await.expect("exactly the cap");
    assert_eq!(sink.written(), 8);
    assert!(!sink.exceeded());

    let error = sink.write_all(b"9").await.expect_err("one byte past");
    assert!(sink.exceeded());
    assert_eq!(sink.written(), 8, "nothing past the cap is buffered");
    assert!(
        error.to_string().contains("KOPIUR_UI_MAX_MANIFEST_BYTES"),
        "the message must name the knob: {error}"
    );
    assert_eq!(sink.into_inner(), b"12345678");
}

#[tokio::test]
async fn a_single_oversized_write_is_refused_whole() {
    let mut sink = CappedSink::new(Vec::new(), 4);
    sink.write_all(b"0123456789")
        .await
        .expect_err("larger than the cap");
    assert!(sink.exceeded());
    assert_eq!(sink.written(), 0, "a half-buffered manifest is not JSON");
}

// --- download sizing ----------------------------------------------------

#[test]
fn a_download_is_refused_before_it_starts_when_it_cannot_be_promised() {
    let sized = entry(serde_json::json!({
        "name": "a.txt", "type": "f", "obj": "k1", "size": 16
    }));
    assert_eq!(download_size(&sized, "a.txt", 1024).expect("in budget"), 16);

    // Above the cap: a 413 naming both numbers, before a byte moves.
    let error = download_size(&sized, "a.txt", 8).expect_err("over the cap");
    assert_eq!(error.status(), 413);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:download-too-large");
    assert!(
        error.0.what.contains("16") && error.0.what.contains('8'),
        "{:?}",
        error.0.what
    );
    assert!(
        error.0.fix.contains("KOPIUR_UI_MAX_DOWNLOAD_BYTES"),
        "{:?}",
        error.0.fix
    );

    // No recorded size: a Content-Length cannot be promised, so it is a 422
    // that points at the streaming CLI rather than a silent truncation.
    let no_size = entry(serde_json::json!({ "name": "s", "type": "f", "obj": "k1" }));
    let error = download_size(&no_size, "s", 1024).expect_err("no size");
    assert_eq!(error.status(), 422);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:download-size-unknown");
    assert!(
        error.0.fix.contains("kubectl kopiur cat"),
        "{:?}",
        error.0.fix
    );

    // A negative size is nonsense, not a zero-byte file.
    let negative = entry(serde_json::json!({
        "name": "s", "type": "f", "obj": "k1", "size": -1
    }));
    assert_eq!(
        download_size(&negative, "s", 1024)
            .expect_err("negative")
            .status(),
        422
    );

    // Exactly at the cap is allowed; the check is `>`, not `>=`.
    let exact = entry(serde_json::json!({
        "name": "a", "type": "f", "obj": "k1", "size": 8
    }));
    assert_eq!(download_size(&exact, "a", 8).expect("exactly the cap"), 8);
}

#[test]
fn the_download_response_commits_the_length_and_refuses_sniffing() {
    let response = download_response("a b.txt", 16, Body::empty());
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "application/octet-stream"
    );
    assert_eq!(headers.get(header::CONTENT_LENGTH).unwrap(), "16");
    assert_eq!(
        headers.get(header::CONTENT_DISPOSITION).unwrap(),
        "attachment; filename*=UTF-8''a%20b.txt"
    );
    assert_eq!(
        headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
}
