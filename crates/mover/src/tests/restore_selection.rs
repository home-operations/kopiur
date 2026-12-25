//! The partial-restore selection probe (#689): symlink refusal, real
//! parents, and the missing-paths verdict.

use super::*;

// --- #689: partial restore selection probe -------------------------------

#[cfg(unix)]
#[test]
fn check_selected_target_refuses_symlinks_and_creates_real_parents() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let r = root.path();
    std::fs::create_dir_all(r.join("docs")).unwrap();
    std::fs::write(r.join("docs/other.txt"), b"x").unwrap();
    symlink(outside.path(), r.join("linked")).unwrap();
    symlink(outside.path(), r.join("docs/album")).unwrap();
    std::fs::write(r.join("afile"), b"x").unwrap();

    // Fine: an existing parent, and a missing parent chain (created on demand).
    check_selected_target(r, "docs/report.odt", TargetPrep::CreateParents).unwrap();
    check_selected_target(r, "new/deep/f.txt", TargetPrep::CheckOnly).unwrap();
    assert!(!r.join("new").exists(), "CheckOnly creates nothing");
    check_selected_target(r, "new/deep/f.txt", TargetPrep::CreateParents).unwrap();
    assert!(r.join("new/deep").is_dir());
    assert!(
        !r.join("new/deep/f.txt").exists(),
        "the selected path itself is not created"
    );

    // A symlinked ANCESTOR, or a symlinked target, is refused — and nothing
    // is created through it.
    for rel in [
        "linked/sub/report.odt",
        "linked",
        "docs/album",
        "docs/album/01.mp3",
    ] {
        for prep in [TargetPrep::CheckOnly, TargetPrep::CreateParents] {
            let err = check_selected_target(r, rel, prep).unwrap_err();
            assert!(
                matches!(
                    err,
                    MoverError::Restore(RestoreError::RestoreTargetSymlink { .. })
                ),
                "{rel} {prep:?}: {err:?}"
            );
        }
    }
    assert!(
        std::fs::read_dir(outside.path()).unwrap().next().is_none(),
        "nothing may be written outside the target"
    );

    // A file where a directory is needed is refused, not followed.
    assert!(matches!(
        check_selected_target(r, "afile/x", TargetPrep::CreateParents),
        Err(MoverError::Restore(RestoreError::RestoreTargetDir { .. }))
    ));
    let msg = MoverError::from(RestoreError::RestoreTargetSymlink {
        path: r.join("linked"),
    })
    .to_string();
    assert!(
        msg.contains("symbolic link") && msg.contains("Fix:"),
        "{msg}"
    );
}

/// The exact #704 review case: the live PVC holds `docs -> archive` (a
/// RELATIVE link to a sibling) and `docs/sub/report.odt` is selected. The
/// guard must refuse it in both passes and must NOT create `archive/sub`
/// through the link — the `create_dir_all` it replaced did exactly that.
#[cfg(unix)]
#[test]
fn check_selected_target_refuses_a_relative_symlinked_parent_without_mkdir_through_it() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let r = root.path();
    std::fs::create_dir(r.join("archive")).unwrap();
    symlink("archive", r.join("docs")).unwrap();
    for prep in [TargetPrep::CheckOnly, TargetPrep::CreateParents] {
        let err = check_selected_target(r, "docs/sub/report.odt", prep).unwrap_err();
        match err {
            MoverError::Restore(RestoreError::RestoreTargetSymlink { path }) => {
                assert_eq!(path, r.join("docs"))
            }
            other => panic!("{prep:?}: expected RestoreTargetSymlink, got {other:?}"),
        }
    }
    assert!(
        !r.join("archive/sub").exists(),
        "nothing may be created through the symlinked parent"
    );
}

#[test]
fn missing_selection_paths_keeps_only_absent_paths_in_order() {
    let kinds = vec![
        (
            "docs/report.odt".to_string(),
            SnapshotPathKind::NonDirectory,
        ),
        ("typo/x".to_string(), SnapshotPathKind::Missing),
        ("music/album".to_string(), SnapshotPathKind::Directory),
        ("also/gone".to_string(), SnapshotPathKind::Missing),
    ];
    assert_eq!(
        missing_selection_paths(&kinds),
        vec!["typo/x".to_string(), "also/gone".to_string()]
    );
    assert!(missing_selection_paths(&kinds[..1]).is_empty());
}

#[test]
fn restore_paths_missing_message_is_actionable_and_terminal() {
    let err = MoverError::from(RestoreError::RestorePathsMissing {
        snapshot_id: "k123".into(),
        missing: vec!["docs/typo.odt".into()],
    });
    let msg = err.to_string();
    assert!(msg.contains("\"docs/typo.odt\""), "{msg}");
    assert!(msg.contains("k123"), "{msg}");
    assert!(msg.contains("Nothing was restored"), "{msg}");
    assert!(msg.contains("Fix: correct spec.selection.paths"), "{msg}");
    // A missing path never appears by retrying the same Job.
    assert!(!err.retry_recommended());
}

// --- MOV-1: the stale-id self-heal's start-time gate on the restore paths ---
//
// kopia reports the recorded id NotFound, and the listing holds exactly one
// OTHER snapshot at the anchor's path. Without a parseable start_time that
// path-only match could be the identity's NEXT backup, so the restore must
// fail with the not-found error and never touch the other id; with a
// start_time matching that entry it is the pinned rewrite, so it heals.

/// The other snapshot's start time; an anchor carrying it heals to `other`.
pub(super) const HEAL_START: &str = "2026-06-19T05:54:19Z";

/// A kopia shim: `stale-id` is NotFound everywhere, the listing holds one
/// `other` snapshot at `/pvc/db` (started [`HEAL_START`]), and every
/// operation on `other` succeeds. Every argv is appended to `log`.
#[cfg(unix)]
pub(super) fn heal_shim(log: &std::path::Path) -> Shim {
    shim(&format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$*" in
  "snapshot list"*)
    echo '[{{"id":"other","source":{{"host":"prod","userName":"mydb","path":"/pvc/db"}},"startTime":"{HEAL_START}","endTime":"{HEAL_START}","rootEntry":{{"name":"db","obj":"kroot","type":"d"}}}}]'
    exit 0 ;;
  *stale-id*) echo "unable to find snapshot stale-id" 1>&2; exit 1 ;;
  *other*) exit 0 ;;
  *) echo "unexpected argv: $*" 1>&2; exit 9 ;;
esac
"#,
        log = log.display(),
    ))
}

/// A restore op of `stale-id` into `target`, anchored at `/pvc/db`.
pub(super) fn heal_restore_op(target: &str, start: Option<&str>, paths: &[&str]) -> RestoreOp {
    let mut op: RestoreOp = serde_json::from_value(serde_json::json!({
        "source": { "snapshot": "stale-id" },
        "targetPath": target,
        "paths": paths,
    }))
    .unwrap();
    op.anchor = match start {
        Some(s) => anchor_with_start_time("/pvc/db", s),
        None => anchor_without_start_time("/pvc/db"),
    };
    op
}

/// Whether any logged kopia invocation acted on the `other` snapshot.
pub(super) fn touched_other(log: &std::path::Path) -> bool {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .any(|l| !l.starts_with("snapshot list") && l.contains("other"))
}

#[cfg(unix)]
#[tokio::test]
async fn restore_with_heal_without_start_time_refuses_the_path_only_match() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let op = heal_restore_op("/data", None, &[]);
    let err = restore_with_heal(&s.client(), &op, "stale-id")
        .await
        .expect_err("no start_time: the original not-found must surface");
    assert_gone(&err, KopiaOp::SnapshotRestore, HealRefusal::NoStartTime);
    assert!(
        !touched_other(&log),
        "the other snapshot must never be restored"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn restore_with_heal_with_matching_start_time_heals() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let op = heal_restore_op("/data", Some(HEAL_START), &[]);
    let restored = restore_with_heal(&s.client(), &op, "stale-id")
        .await
        .expect("a start-time anchor heals to the pinned rewrite");
    assert_eq!(restored, "other");
    assert!(touched_other(&log));
}

#[cfg(unix)]
#[tokio::test]
async fn restore_selected_paths_without_start_time_refuses_the_path_only_match() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let target = tempfile::tempdir().unwrap();
    let s = heal_shim(&log);
    let target_path = target.path().to_str().unwrap();
    let op = heal_restore_op(target_path, None, &["docs"]);
    let err = restore_selected_paths(&s.client(), &op, "stale-id", &["docs".to_string()])
        .await
        .expect_err("no start_time: the original not-found must surface");
    assert_gone(&err, KopiaOp::RestorePathProbe, HealRefusal::NoStartTime);
    assert!(
        !touched_other(&log),
        "the other snapshot must never be probed or restored"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn restore_selected_paths_with_matching_start_time_heals() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let target = tempfile::tempdir().unwrap();
    let s = heal_shim(&log);
    let target_path = target.path().to_str().unwrap();
    let op = heal_restore_op(target_path, Some(HEAL_START), &["docs"]);
    let restored = restore_selected_paths(&s.client(), &op, "stale-id", &["docs".to_string()])
        .await
        .expect("a start-time anchor heals to the pinned rewrite");
    assert_eq!(restored, "other");
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.lines()
            .any(|l| l.starts_with("snapshot restore other/docs")),
        "{log}"
    );
}

/// A refused heal is the actionable `SnapshotIdGone`: still class `NotFound`
/// (terminal), naming the id, why it was not re-resolved, and the fix.
pub(super) fn assert_gone(err: &MoverError, want_op: KopiaOp, want: HealRefusal) {
    match err {
        MoverError::SnapshotIdGone { op, why, .. } => {
            assert_eq!(*op, want_op);
            assert_eq!(std::mem::discriminant(why), std::mem::discriminant(&want));
        }
        other => panic!("expected SnapshotIdGone, got {other:?}"),
    }
    assert_eq!(err.kopia_class(), KopiaErrorClass::NotFound);
    assert!(!err.retry_recommended());
    let msg = err.to_string();
    assert!(
        msg.contains("snapshot `stale-id` no longer exists in the repository"),
        "{msg}"
    );
    assert_why(&msg, want);
}

/// The why half names the actual reason (and only it); the fix is always there.
pub(super) fn assert_why(msg: &str, want: HealRefusal) {
    let gate = msg.contains("the restore source carried no start time to re-resolve it safely");
    let gone = msg.contains("It was deleted or expired");
    let list = msg.contains("listing the repository's snapshots failed");
    let want = match want {
        HealRefusal::NoStartTime => (true, false, false),
        HealRefusal::NoMatch => (false, true, false),
        HealRefusal::ListFailed(_) => (false, false, true),
    };
    assert_eq!((gate, gone, list), want, "{msg}");
    assert!(
        msg.contains("Fix: create a NEW Restore (it re-resolves the snapshot's current id)"),
        "{msg}"
    );
    assert!(msg.contains("`kubectl kopiur snapshots list`"), "{msg}");
    assert!(msg.contains("fromPolicy/identity with asOf"), "{msg}");
}

/// The gate was open but the re-resolving `snapshot list` failed: the message
/// says so (with kopia's error), never "deleted or expired".
#[cfg(unix)]
#[tokio::test]
async fn restore_with_heal_with_a_failed_relisting_says_the_listing_failed() {
    let s = shim(
        r#"#!/bin/sh
case "$*" in
  "snapshot list"*) echo "error connecting to repository: dial tcp: i/o timeout" 1>&2; exit 1 ;;
  *stale-id*) echo "unable to find snapshot stale-id" 1>&2; exit 1 ;;
  *) echo "unexpected argv: $*" 1>&2; exit 9 ;;
esac
"#,
    );
    let op = heal_restore_op("/data", Some(HEAL_START), &[]);
    let err = restore_with_heal(&s.client(), &op, "stale-id")
        .await
        .expect_err("the re-resolving list failed");
    assert_gone(
        &err,
        KopiaOp::SnapshotRestore,
        HealRefusal::ListFailed(String::new()),
    );
    assert!(err.to_string().contains("i/o timeout"), "{err}");
}

/// The gate was OPEN (a start time) but no snapshot matches it: genuinely gone,
/// and the message must not blame the missing start time.
#[cfg(unix)]
#[tokio::test]
async fn restore_with_heal_with_no_matching_snapshot_reports_it_gone() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let op = heal_restore_op("/data", Some("2020-01-01T00:00:00Z"), &[]);
    let err = restore_with_heal(&s.client(), &op, "stale-id")
        .await
        .expect_err("no snapshot started at the anchor's time");
    assert_gone(&err, KopiaOp::SnapshotRestore, HealRefusal::NoMatch);
    assert!(!touched_other(&log));
}

/// A finished restore records when it ran. Nothing ever wrote `status.timing`,
/// so a completed Restore read as one that had not started.
#[cfg(unix)]
#[tokio::test]
async fn a_finished_restore_records_when_it_ran() {
    let dir = tempfile::tempdir().unwrap();
    let s = heal_shim(&dir.path().join("argv.log"));
    let mut op = heal_restore_op("/data", None, &[]);
    op.source = RestoreSelection::Snapshot("other".into());
    let before = chrono::Utc::now();
    let update = run_restore(&s.client(), &op, &log_only_restore_reporter())
        .await
        .expect("the shim restores `other`");
    let timing = update.timing.as_ref().expect("the run is timed");
    let at = |t: &Option<String>| -> chrono::DateTime<chrono::Utc> {
        t.as_deref().expect("set").parse().expect("RFC3339")
    };
    assert!(at(&timing.start_time) >= before);
    assert!(at(&timing.end_time) >= at(&timing.start_time));
    assert_eq!(at(&timing.end_time), update.observed_at);
    // `Restore.status.timing` has these two fields and no others.
    let body = update.as_patch_body();
    let keys: Vec<&String> = body["status"]["timing"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(keys, ["endTime", "startTime"]);
    assert!(update.resolved.is_none(), "the controller pinned this one");
}

/// A snapshot the MOVER resolved is pinned by the mover, so the mover has to
/// record the repository too: the controller never writes that pin.
#[cfg(unix)]
#[tokio::test]
async fn a_restore_the_mover_resolved_records_its_repository() {
    let dir = tempfile::tempdir().unwrap();
    let s = heal_shim(&dir.path().join("argv.log"));
    let mut op: RestoreOp = serde_json::from_value(serde_json::json!({
        "source": { "resolve": {
            "username": "mydb", "hostname": "prod", "sourcePath": "/pvc/db",
            "offset": 0, "onMissing": "Fail",
        } },
        "targetPath": "/data",
        "repository": { "kind": "Repository", "name": "nas", "namespace": "media" },
    }))
    .expect("a restore op decodes");
    let update = run_restore(&s.client(), &op, &log_only_restore_reporter())
        .await
        .expect("the listing holds `other`");
    let resolved = update.resolved.expect("the mover pins what it resolved");
    assert_eq!(resolved.kopia_snapshot_id.as_deref(), Some("other"));
    assert_eq!(resolved.repository, op.repository.take());
}

#[cfg(unix)]
fn log_only_restore_reporter() -> StatusReporter {
    StatusReporter::log_only(kopiur_mover::workspec::TargetRef {
        api_version: "kopiur.home-operations.com/v1alpha1".into(),
        kind: "Restore".into(),
        name: "app".into(),
        namespace: "media".into(),
        claim_key: None,
    })
}
