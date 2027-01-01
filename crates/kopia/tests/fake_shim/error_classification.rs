//! How a failed kopia invocation surfaces: exit code, stderr tail, error
//! class, empty or malformed stdout, and a missing binary.

use super::*;

#[tokio::test]
async fn nonzero_exit_surfaces_code_and_stderr_and_class() {
    let s = shim(
        r#"#!/bin/sh
echo "Snapshotting root@host:/nonexistent ..." 1>&2
echo "encountered 2 errors:" 1>&2
echo "failed to prepare source: lstat /nonexistent: no such file or directory" 1>&2
exit 1
"#,
    );
    let session = s.session();
    let err = session
        .snapshot_create("/nonexistent", &BTreeMap::new(), None)
        .await
        .expect_err("should fail");
    match err {
        KopiaError::NonZeroExit {
            code,
            class,
            stderr_tail,
            ..
        } => {
            assert_eq!(code, Some(1));
            // "no such file or directory" classifies as NotFound.
            assert_eq!(class, KopiaErrorClass::NotFound);
            assert!(stderr_tail.contains("no such file or directory"));
            // Progress line retained in tail too (we keep last N lines).
            assert!(stderr_tail.contains("failed to prepare source"));
        }
        other => panic!("expected NonZeroExit, got {other:?}"),
    }
}

#[tokio::test]
async fn stderr_streamed_lines_still_fully_captured_in_tail() {
    // Regression for the stderr line-streaming refactor: kopia's stderr is read
    // line-by-line (and echoed to logs at debug, target `kopia`) instead of
    // slurped whole. Prove every line — including a final line with NO trailing
    // newline — still reaches the failure tail.
    let s = shim(
        r#"#!/bin/sh
echo "first progress line" 1>&2
echo "second progress line" 1>&2
printf "final line without newline" 1>&2
exit 3
"#,
    );
    let session = s.session();
    let err = session
        .repository_status()
        .await
        .expect_err("nonzero exit should surface");
    match err {
        KopiaError::NonZeroExit {
            code, stderr_tail, ..
        } => {
            assert_eq!(code, Some(3));
            assert!(stderr_tail.contains("first progress line"), "{stderr_tail}");
            assert!(
                stderr_tail.contains("second progress line"),
                "{stderr_tail}"
            );
            assert!(
                stderr_tail.contains("final line without newline"),
                "{stderr_tail}"
            );
        }
        other => panic!("expected NonZeroExit, got {other:?}"),
    }
}

#[tokio::test]
async fn auth_failure_classified() {
    let s = shim(
        r#"#!/bin/sh
echo "ERROR error connecting to repository: invalid repository password" 1>&2
exit 1
"#,
    );
    let client = s.client();
    let err = client
        .repository_connect(
            &ConnectSpec::Filesystem {
                path: PathBuf::from("/repo"),
            },
            Default::default(),
        )
        .await
        .expect_err("should fail");
    assert_eq!(err.class(), KopiaErrorClass::AuthFailure);
    assert!(!err.class().is_retryable());
}

#[tokio::test]
async fn empty_stdout_is_empty_output_error() {
    // Exit 0 but no JSON on stdout (only progress on stderr) → EmptyOutput.
    let s = shim(
        r#"#!/bin/sh
echo "Finished quick maintenance." 1>&2
exit 0
"#,
    );
    let session = s.session();
    let err = session.repository_status().await.expect_err("no json");
    assert!(matches!(err, KopiaError::EmptyOutput { .. }));
}

#[tokio::test]
async fn malformed_json_is_parse_error() {
    let s = shim(
        r#"#!/bin/sh
echo '{not valid json'
exit 0
"#,
    );
    let session = s.session();
    let err = session.repository_status().await.expect_err("bad json");
    assert!(matches!(err, KopiaError::Json { .. }));
}

#[tokio::test]
async fn spawn_failure_when_binary_missing() {
    let client = KopiaClient::builder()
        .binary("/definitely/not/a/real/kopia/binary")
        .build();
    let session = DirectClient::assume_connected(&client);
    let err = session.repository_status().await.expect_err("spawn fails");
    assert!(matches!(err, KopiaError::Spawn { .. }));
    assert_eq!(err.class(), KopiaErrorClass::Unknown);
}

#[tokio::test]
async fn snapshot_delete_and_restore_use_exit_code_only() {
    // These subcommands emit no JSON; success is exit 0.
    let s = shim(
        r#"#!/bin/sh
echo "Restored 2 files, 2 directories and 0 symbolic links (12 B)." 1>&2
exit 0
"#,
    );
    let session = s.session();
    session.snapshot_restore("abc", "/target").await.unwrap();
    session.snapshot_delete("abc").await.unwrap();
}
