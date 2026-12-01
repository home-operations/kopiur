//! `snapshot create` through the real client: the unchanged (deduped) outcome
//! (#351), stdout parsing past stderr progress, tags and override source.

use super::*;

// --- #351: kopia exits 0 and writes NO manifest ---------------------------

/// The exact shape of #351, reproduced byte-for-byte from the reporter's
/// capture: `kopia snapshot create --json` exits **0**, stdout is empty, and
/// the only explanation is one stderr line.
///
/// Before the fix this became `EmptyOutput` → class `Unknown` → non-retryable →
/// the `Snapshot` CR failed terminally, for a source that was simply not
/// changing.
#[tokio::test]
async fn snapshot_create_reports_unchanged_when_kopia_deduped() {
    let s = shim(
        r#"#!/bin/sh
echo "Snapshotting actual@default:/pvc/actual ..." 1>&2
echo " Not saving snapshot because no files have been changed since previous snapshot" 1>&2
exit 0
"#,
    );
    let client = client_for(&s);
    let outcome = client
        .snapshot_create_outcome_with(
            "/data",
            &BTreeMap::new(),
            Some("actual@default:/pvc/actual"),
            &SnapshotCreateOptions::default(),
        )
        .await
        .expect("a deduped create is a SUCCESS, not an error");
    assert_eq!(outcome, SnapshotCreateOutcome::Unchanged);
}

/// The other half of the contract: an exit-0-with-no-JSON that kopia did NOT
/// explain as a dedupe is still a hard failure. Only the one known-benign
/// message is special-cased — everything else stays loud.
#[tokio::test]
async fn snapshot_create_empty_stdout_without_the_marker_still_fails() {
    let s = shim(
        r#"#!/bin/sh
echo "Snapshotting root@host:/data ..." 1>&2
echo "something entirely unexpected happened" 1>&2
exit 0
"#,
    );
    let client = client_for(&s);
    let err = client
        .snapshot_create_outcome_with(
            "/data",
            &BTreeMap::new(),
            None,
            &SnapshotCreateOptions::default(),
        )
        .await
        .expect_err("an unexplained empty stdout must not be silently swallowed");
    match err {
        KopiaError::EmptyOutput { stderr_tail, .. } => {
            // The whole point of carrying the tail: the operator can see WHY.
            assert!(
                stderr_tail.contains("something entirely unexpected"),
                "stderr must ride the error, got: {stderr_tail:?}"
            );
        }
        other => panic!("expected EmptyOutput, got {other:?}"),
    }
}

/// A normal create still returns `Created` through the outcome API, so the
/// enum is not a special-case-only path.
#[tokio::test]
async fn snapshot_create_outcome_returns_created_on_a_normal_run() {
    let s = shim(
        r#"#!/bin/sh
echo "Snapshotting root@host:/data ..." 1>&2
echo '{"id":"deadbeef","source":{"host":"h","userName":"u","path":"/data"},"description":"","startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z"}'
exit 0
"#,
    );
    let client = client_for(&s);
    let outcome = client
        .snapshot_create_outcome_with(
            "/data",
            &BTreeMap::new(),
            None,
            &SnapshotCreateOptions::default(),
        )
        .await
        .expect("normal create");
    match outcome {
        SnapshotCreateOutcome::Created(r) => assert_eq!(r.id, "deadbeef"),
        SnapshotCreateOutcome::Unchanged => panic!("a run that wrote a manifest is not Unchanged"),
    }
}

#[tokio::test]
async fn snapshot_create_parses_stdout_json_ignoring_stderr_progress() {
    // Emulate kopia: progress to stderr, JSON result to stdout, exit 0.
    let s = shim(
        r#"#!/bin/sh
echo "Snapshotting root@host:/data ..." 1>&2
echo "  \\ 0 hashing, 2 hashed (12 B), 0 cached" 1>&2
echo '{"id":"deadbeef","source":{"host":"h","userName":"u","path":"/data"},"description":"","startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z","rootEntry":{"name":"data","type":"d","obj":"k123","summ":{"size":12,"files":2,"symlinks":0,"dirs":1,"numFailed":0}}}'
exit 0
"#,
    );
    let client = client_for(&s);
    let res = client
        .snapshot_create("/data", &BTreeMap::new(), None)
        .await
        .expect("should parse success");
    assert_eq!(res.id, "deadbeef");
    assert_eq!(res.source.identity(), "u@h:/data");
    assert_eq!(res.total_bytes(), 12);
    assert_eq!(res.file_count(), 2);
}

#[tokio::test]
async fn snapshot_create_passes_tags_as_args() {
    // The shim echoes its own args to stderr; we assert success and that the
    // JSON still parses. (Tag wiring itself is covered by the unit test on
    // arg construction; here we prove tags don't break invocation.)
    let s = shim(
        r#"#!/bin/sh
echo "args: $@" 1>&2
echo '{"id":"t1","source":{"host":"h","userName":"u","path":"/d"},"startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z"}'
exit 0
"#,
    );
    let client = client_for(&s);
    let mut tags = BTreeMap::new();
    tags.insert("app".to_string(), "db".to_string());
    let res = client.snapshot_create("/d", &tags, None).await.unwrap();
    assert_eq!(res.id, "t1");
}

#[tokio::test]
async fn snapshot_create_passes_override_source() {
    // The shim exits non-zero UNLESS it is invoked with the resolved identity as
    // `--override-source u@h:/d`, proving Kopiur records snapshots under the
    // operator identity, not the pod's (ADR §4.2).
    let s = shim(
        r#"#!/bin/sh
case "$*" in
  *"--override-source u@h:/d"*)
    echo '{"id":"ok","source":{"host":"h","userName":"u","path":"/d"},"startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z"}'
    exit 0 ;;
  *) echo "missing --override-source: $*" 1>&2; exit 7 ;;
esac
"#,
    );
    let client = client_for(&s);
    let res = client
        .snapshot_create("/d", &BTreeMap::new(), Some("u@h:/d"))
        .await
        .expect("override-source must be passed through");
    assert_eq!(res.id, "ok");
}
