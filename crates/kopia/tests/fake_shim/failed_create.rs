//! A failed `snapshot create` leaves nothing behind (#933).
//!
//! kopia saves the snapshot manifest BEFORE it reports fatal file errors, so an
//! exit-1 create still wrote one, complete but missing files, and printed it on
//! stdout. The client deletes it: nothing else ever learns its id.

use super::*;
use kopiur_kopia::{StdinOutcome, StdinSnapshot};
use tokio::io::AsyncWriteExt;

/// A shim that appends every argv to `$log`, fails `snapshot create` after
/// printing `manifest`, and exits `delete_exit` for `snapshot delete`.
fn failing_create_shim(manifest: &str, delete_exit: i32) -> (Shim, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("argv.log");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$*" in
  "snapshot create"*)
    case "$*" in *--stdin-file*) cat > /dev/null ;; esac
    printf '%s\n' '{manifest}'
    echo 'Error when processing "bad": unable to read directory: open /d/bad: permission denied' 1>&2
    echo "Found 1 fatal error(s) while snapshotting u@h:/d." 1>&2
    exit 1 ;;
  "snapshot delete"*) echo "delete refused" 1>&2; exit {delete_exit} ;;
esac
"#,
        log = log.display()
    );
    (shim_in(dir, &script), log)
}

/// The manifest kopia 0.23.1 prints for a create with one unreadable directory.
const PARTIAL: &str = r#"{"id":"cbffc584","source":{"host":"h","userName":"u","path":"/d"},"startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z","rootEntry":{"name":"d","type":"d","obj":"k1","summ":{"size":3,"files":1,"dirs":2,"numFailed":1,"errors":[{"path":"bad","error":"permission denied"}]}}}"#;

fn deletes(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .expect("argv log")
        .lines()
        .filter(|l| l.starts_with("snapshot delete"))
        .map(str::to_string)
        .collect()
}

#[track_caller]
fn assert_create_failure(err: &KopiaError) {
    match err {
        KopiaError::NonZeroExit {
            class, stderr_tail, ..
        } => {
            assert_eq!(*class, KopiaErrorClass::PermissionDenied);
            assert!(stderr_tail.contains("fatal error(s)"), "{stderr_tail}");
        }
        other => panic!("expected the create's own NonZeroExit, got {other:?}"),
    }
}

#[tokio::test]
async fn failed_create_deletes_the_manifest_kopia_saved() {
    let (s, log) = failing_create_shim(PARTIAL, 0);
    let err = s
        .session()
        .snapshot_create_outcome_with(
            "/d",
            &BTreeMap::new(),
            None,
            &SnapshotCreateOptions::default(),
        )
        .await
        .expect_err("exit 1 is a failure");
    assert_create_failure(&err);
    let deleted = deletes(&log);
    assert_eq!(deleted.len(), 1, "{deleted:?}");
    assert!(
        deleted[0].starts_with("snapshot delete cbffc584 --delete"),
        "{deleted:?}"
    );
}

/// The convenience form shares the contract.
#[tokio::test]
async fn failed_plain_create_deletes_the_manifest_too() {
    let (s, log) = failing_create_shim(PARTIAL, 0);
    let err = s
        .session()
        .snapshot_create("/d", &BTreeMap::new(), None)
        .await
        .expect_err("exit 1 is a failure");
    assert_create_failure(&err);
    assert_eq!(deletes(&log).len(), 1);
}

#[tokio::test]
async fn failed_stdin_create_deletes_the_manifest_too() {
    let (s, log) = failing_create_shim(PARTIAL, 0);
    let err = s
        .session()
        .snapshot_create_stdin_outcome_with(
            StdinSnapshot {
                source_path: "/d",
                stdin_file: "dump.sql",
                tags: &BTreeMap::new(),
                override_source: None,
                opts: &SnapshotCreateOptions::default(),
                finalize_timeout: None,
            },
            async |w| {
                w.write_all(b"payload").await.expect("write");
                Ok(StdinOutcome::Commit { bytes: 7 })
            },
        )
        .await
        .expect_err("exit 1 is a failure");
    assert_create_failure(&err);
    assert_eq!(deletes(&log).len(), 1);
}

/// A cleanup that fails must not hide why the backup failed.
#[tokio::test]
async fn failed_cleanup_still_reports_the_original_error() {
    let (s, log) = failing_create_shim(PARTIAL, 1);
    let err = s
        .session()
        .snapshot_create("/d", &BTreeMap::new(), None)
        .await
        .expect_err("exit 1 is a failure");
    assert_create_failure(&err);
    assert_eq!(deletes(&log).len(), 1, "the cleanup was attempted");
}

/// No manifest on stdout means kopia saved none: nothing is deleted.
#[tokio::test]
async fn failed_create_without_a_manifest_deletes_nothing() {
    for stdout in ["", "not json {", r#"{"id":""}"#, r#"{"other":1}"#] {
        let (s, log) = failing_create_shim(stdout, 0);
        let err = s
            .session()
            .snapshot_create("/d", &BTreeMap::new(), None)
            .await
            .expect_err("exit 1 is a failure");
        assert_create_failure(&err);
        assert!(deletes(&log).is_empty(), "stdout {stdout:?}");
    }
}
