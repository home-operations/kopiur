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
                matches!(err, MoverError::RestoreTargetSymlink { .. }),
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
        Err(MoverError::RestoreTargetDir { .. })
    ));
    let msg = MoverError::RestoreTargetSymlink {
        path: r.join("linked"),
    }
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
            MoverError::RestoreTargetSymlink { path } => assert_eq!(path, r.join("docs")),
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
    let err = MoverError::RestorePathsMissing {
        snapshot_id: "k123".into(),
        missing: vec!["docs/typo.odt".into()],
    };
    let msg = err.to_string();
    assert!(msg.contains("\"docs/typo.odt\""), "{msg}");
    assert!(msg.contains("k123"), "{msg}");
    assert!(msg.contains("Nothing was restored"), "{msg}");
    assert!(msg.contains("Fix: correct spec.selection.paths"), "{msg}");
    // A missing path never appears by retrying the same Job.
    assert!(!err.retry_recommended());
}
