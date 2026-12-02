//! Reading kopia output: JSON extraction past progress lines, and the
//! stable op label for every command variant.

use super::*;

#[test]
fn extract_json_skips_leading_progress() {
    let out = "Snapshotting root@host:/p ...\n{\"id\":\"abc\"}\n";
    assert_eq!(extract_json(out), Some("{\"id\":\"abc\"}"));
}

#[test]
fn extract_json_array() {
    assert_eq!(
        extract_json("[\n {\"id\":\"x\"}\n]"),
        Some("[\n {\"id\":\"x\"}\n]")
    );
}

#[test]
fn extract_json_none_when_no_brace() {
    assert_eq!(extract_json("Finished quick maintenance.\n"), None);
}

#[test]
fn kind_str_covers_every_variant() {
    // Exhaustiveness witness: each variant yields a distinct, stable string.
    let all = [
        ConnectSpec::Filesystem { path: "/r".into() },
        ConnectSpec::S3 {
            bucket: "b".into(),
            endpoint: None,
            prefix: None,
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            root_ca_pem: None,
        },
        ConnectSpec::Azure {
            container: "c".into(),
            storage_account: None,
            prefix: None,
        },
        ConnectSpec::Gcs {
            bucket: "b".into(),
            prefix: None,
            credentials_file: None,
        },
        ConnectSpec::B2 {
            bucket: "b".into(),
            prefix: None,
        },
        ConnectSpec::Sftp {
            host: "h".into(),
            path: "/p".into(),
            port: None,
            username: None,
            keyfile: None,
            known_hosts: None,
        },
        ConnectSpec::WebDav { url: "u".into() },
        ConnectSpec::Rclone {
            remote_path: "r".into(),
            config_file: None,
            startup_timeout: None,
        },
        ConnectSpec::Gdrive {
            folder_id: "f".into(),
            credentials_file: None,
        },
        ConnectSpec::FromConfig {
            file: None,
            token: None,
        },
        ConnectSpec::Server {
            url: "u".into(),
            fingerprint: None,
        },
    ];
    let kinds: Vec<&str> = all.iter().map(|s| s.kind_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "filesystem",
            "s3",
            "azure",
            "gcs",
            "b2",
            "sftp",
            "webdav",
            "rclone",
            "gdrive",
            "from-config",
            "server"
        ]
    );
}

fn raw(code: i32, stdout: &str, stderr: &str) -> RawOutput {
    RawOutput {
        code: Some(code),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    }
}

/// The one shared create-outcome decode (both the PVC and the stdin runner):
/// JSON → `Created`, the dedupe marker → `Unchanged`, any other silence →
/// `EmptyOutput` carrying kopia's stderr.
#[test]
fn decode_create_outcome_maps_json_unchanged_and_empty() {
    let json = r#"{"id":"k1","source":{"host":"h","userName":"u","path":"/data"},
        "startTime":"2026-01-01T00:00:00Z","endTime":"2026-01-01T00:00:01Z"}"#;
    match decode_create_outcome(&raw(0, &format!("progress\n{json}\n"), "")) {
        Ok(SnapshotCreateOutcome::Created(r)) => {
            assert_eq!(r.id, "k1");
            assert_eq!(r.source.path, "/data");
        }
        other => panic!("expected Created, got {other:?}"),
    }

    let deduped = raw(
        0,
        "",
        " Not saving snapshot because no files have been changed since previous snapshot\n",
    );
    assert_eq!(
        decode_create_outcome(&deduped).unwrap(),
        SnapshotCreateOutcome::Unchanged
    );

    match decode_create_outcome(&raw(0, "", "something unexpected\n")) {
        Err(KopiaError::EmptyOutput {
            context,
            stderr_tail,
        }) => {
            assert_eq!(context, "snapshot create result");
            assert_eq!(stderr_tail, "something unexpected");
        }
        other => panic!("expected EmptyOutput, got {other:?}"),
    }

    assert!(matches!(
        decode_create_outcome(&raw(0, "{\"id\":", "")),
        Err(KopiaError::Json { .. })
    ));
}

/// Every runner's non-zero exit is built here: class from stderr, the stderr
/// tail capped at `STDERR_TAIL_LINES` non-blank lines.
#[test]
fn non_zero_exit_classifies_and_tails_stderr() {
    let mut stderr: String = (0..30).map(|i| format!("noise {i}\n\n")).collect();
    stderr.push_str("ERROR invalid repository password\n");
    match non_zero_exit("snapshot create /data".into(), Some(1), &stderr) {
        KopiaError::NonZeroExit {
            args,
            code,
            class,
            stderr_tail,
        } => {
            assert_eq!(args, "snapshot create /data");
            assert_eq!(code, Some(1));
            assert_eq!(class, KopiaErrorClass::AuthFailure);
            let lines: Vec<&str> = stderr_tail.lines().collect();
            assert_eq!(lines.len(), crate::error::STDERR_TAIL_LINES);
            assert_eq!(lines.last(), Some(&"ERROR invalid repository password"));
            assert!(!stderr_tail.contains("noise 0\n"), "{stderr_tail}");
        }
        other => panic!("expected NonZeroExit, got {other:?}"),
    }
}

/// The shared stderr drain logs per line but must hand back the stream
/// byte-for-byte: CRLF endings kept, and a trailing line with no newline kept.
#[tokio::test]
async fn drain_stderr_logged_returns_full_text_byte_for_byte() {
    for input in [
        "first\r\nsecond\r\n\r\nthird\r\n",
        "progress 1\nprogress 2\nfinal line without newline",
        "",
    ] {
        let got = drain_stderr_logged(input.as_bytes()).await.unwrap();
        assert_eq!(got, input);
    }
}

/// Invalid UTF-8 never stops the drain: the bad line decodes lossily and every
/// line after it is still read and returned.
#[tokio::test]
async fn drain_stderr_logged_reads_past_invalid_utf8_to_eof() {
    let input: &[u8] = b"before\n\xff bad \xfe\nafter 1\nafter 2";
    let got = drain_stderr_logged(input).await.unwrap();
    assert_eq!(got, "before\n\u{fffd} bad \u{fffd}\nafter 1\nafter 2");
}
