//! Real-kopia guards for the M2 restore flag sweep and partial in-place
//! restore (#689).

use super::*;

/// Real-kopia guard for the M2 restore flag sweep (issue #216 gap analysis):
/// `kopia snapshot restore` accepts `--parallel 2`, `--skip-times`, and —
/// critically — `--delete-extra`, the flag `enableFileDeletion` was
/// **previously unable to reach at all** (a silent no-op bug: the CRD field
/// existed, but `kopiur_kopia::RestoreOptions` had no `delete_extra` field and
/// `restore_args` never emitted the flag). Restoring into a target that
/// already contains a file NOT present in the snapshot proves `--delete-extra`
/// actually deletes it — not just that kopia accepted the flag on argv.
///
/// Per the semantic gotcha: `--delete-extra` only takes effect if the restore
/// itself succeeds, and kopia's `overwrite-directories` default is already
/// `true`, so this test must NOT pass `--no-overwrite-directories` (that would
/// make the restore fail against the pre-populated, non-empty target).
#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn restore_accepts_m2_flag_sweep_and_deletes_extra_files() {
    let repo_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let source_dir = tempfile::tempdir().unwrap();
    let restore_dir = tempfile::tempdir().unwrap();

    std::fs::write(source_dir.path().join("keep.txt"), b"from the snapshot\n").unwrap();

    let client = isolated_client(config_dir.path());
    client
        .repository_create(
            &ConnectSpec::Filesystem {
                path: repo_dir.path().to_path_buf(),
            },
            Default::default(),
            &Default::default(),
        )
        .await
        .expect("repository create");
    let created = client
        .snapshot_create(
            source_dir.path().to_str().unwrap(),
            &BTreeMap::new(),
            Some("m2user@m2host:/data"),
        )
        .await
        .expect("snapshot create");

    // Pre-populate the restore target with a file NOT in the snapshot — the
    // thing `--delete-extra` is supposed to remove. Without `enableFileDeletion`
    // wired up, this file would silently survive the restore (the additive-only
    // bug this milestone fixes).
    std::fs::write(restore_dir.path().join("stale.txt"), b"leftover\n").unwrap();

    client
        .snapshot_restore_with(
            &created.id,
            restore_dir.path().to_str().unwrap(),
            &RestoreOptions {
                parallel: Some(2),
                skip_times: Some(true),
                delete_extra: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("restore with --parallel 2 --skip-times --delete-extra should succeed");

    // The snapshot's content is present...
    let kept = std::fs::read(restore_dir.path().join("keep.txt")).expect("keep.txt restored");
    assert_eq!(kept, b"from the snapshot\n");
    // ...and the pre-existing extra file is GONE — proving kopia actually
    // accepted and acted on `--delete-extra`, not just that argv parsed.
    assert!(
        !restore_dir.path().join("stale.txt").exists(),
        "stale.txt should have been deleted by --delete-extra"
    );
}

/// Real-kopia guard for partial, in-place restore (#689): restoring a single
/// FILE and a single DIRECTORY out of a snapshot into an existing, populated
/// target writes exactly those paths at the same relative location, and leaves
/// every sibling — including files the snapshot never saw — untouched. Also pins
/// the three facts the mover relies on:
///
/// - `kopia ls <id>/<path>` distinguishes directory / file / missing
///   ([`KopiaClient::snapshot_path_kind`]), so a missing selected path fails
///   before anything is written;
/// - a FILE sub-path restore does NOT create missing parent directories (the
///   mover creates them), while a DIRECTORY restore does;
/// - `--delete-extra` on a sub-path restore prunes only inside that sub-path.
#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn partial_restore_writes_only_selected_paths_in_place() {
    let repo_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let source_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    let src = source_dir.path();
    let tgt = target_dir.path();
    let tgt_str = tgt.to_str().unwrap();

    std::fs::create_dir_all(src.join("docs")).unwrap();
    std::fs::create_dir_all(src.join("music/album")).unwrap();
    std::fs::create_dir_all(src.join("a b")).unwrap();
    std::fs::write(src.join("docs/report.odt"), b"the report\n").unwrap();
    std::fs::write(src.join("docs/other.txt"), b"snapshot other\n").unwrap();
    std::fs::write(src.join("music/album/01.mp3"), b"track one\n").unwrap();
    std::fs::write(src.join("music/album/02.mp3"), b"track two\n").unwrap();
    std::fs::write(src.join("top.txt"), b"snapshot top\n").unwrap();
    std::fs::write(src.join("a b/c d.txt"), b"spaced\n").unwrap();

    let client = isolated_client(config_dir.path());
    client
        .repository_create(
            &ConnectSpec::Filesystem {
                path: repo_dir.path().to_path_buf(),
            },
            Default::default(),
            &Default::default(),
        )
        .await
        .expect("repository create");
    let created = client
        .snapshot_create(src.to_str().unwrap(), &BTreeMap::new(), Some("u@h:/data"))
        .await
        .expect("snapshot create");
    let id = created.id.as_str();

    // The live PVC moved on after the backup: report.odt was deleted, other.txt
    // and top.txt were edited, a new sibling appeared, and the album was
    // partially reorganized (02 deleted, a stray file added).
    std::fs::create_dir_all(tgt.join("docs")).unwrap();
    std::fs::create_dir_all(tgt.join("music/album")).unwrap();
    std::fs::write(tgt.join("docs/other.txt"), b"edited after backup\n").unwrap();
    std::fs::write(tgt.join("docs/new-since-backup.txt"), b"new\n").unwrap();
    std::fs::write(tgt.join("top.txt"), b"edited top\n").unwrap();
    std::fs::write(tgt.join("music/album/01.mp3"), b"track one\n").unwrap();
    std::fs::write(tgt.join("music/album/stray.mp3"), b"stray\n").unwrap();

    // Probe: directory / file / missing.
    assert_eq!(
        client.snapshot_path_kind(id, "music/album").await.unwrap(),
        SnapshotPathKind::Directory
    );
    assert_eq!(
        client
            .snapshot_path_kind(id, "docs/report.odt")
            .await
            .unwrap(),
        SnapshotPathKind::NonDirectory
    );
    assert_eq!(
        client
            .snapshot_path_kind(id, "docs/never-existed.txt")
            .await
            .unwrap(),
        SnapshotPathKind::Missing
    );
    assert_eq!(
        client.snapshot_path_kind(id, "no/such/dir").await.unwrap(),
        SnapshotPathKind::Missing
    );
    assert_eq!(
        client.snapshot_path_kind(id, "a b/c d.txt").await.unwrap(),
        SnapshotPathKind::NonDirectory
    );
    // An unknown manifest id is an ERROR, never "missing path".
    assert!(
        client
            .snapshot_path_kind("deadbeefdeadbeefdeadbeefdeadbeef", "docs")
            .await
            .is_err()
    );

    // 1. A single deleted FILE back into its existing directory.
    client
        .snapshot_restore_path(id, "docs/report.odt", tgt_str, &RestoreOptions::default())
        .await
        .expect("restore one file in place");
    assert_eq!(
        std::fs::read(tgt.join("docs/report.odt")).unwrap(),
        b"the report\n"
    );

    // 2. A DIRECTORY, with --delete-extra: mirrors music/album exactly...
    client
        .snapshot_restore_path(
            id,
            "music/album",
            tgt_str,
            &RestoreOptions {
                delete_extra: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("restore one directory in place");
    assert_eq!(
        std::fs::read(tgt.join("music/album/02.mp3")).unwrap(),
        b"track two\n"
    );
    assert!(
        !tgt.join("music/album/stray.mp3").exists(),
        "--delete-extra prunes inside the selected directory"
    );

    // ...and NOTHING outside the selected paths changed — not even under
    // --delete-extra, and not even siblings in the same directory.
    assert_eq!(
        std::fs::read(tgt.join("docs/other.txt")).unwrap(),
        b"edited after backup\n"
    );
    assert_eq!(
        std::fs::read(tgt.join("docs/new-since-backup.txt")).unwrap(),
        b"new\n"
    );
    assert_eq!(std::fs::read(tgt.join("top.txt")).unwrap(), b"edited top\n");

    // 3. A file whose parent directory is gone: kopia will NOT create it (the
    // mover's job) — the restore fails until the parent exists.
    let defaults = RestoreOptions::default();
    let restore_spaced = || client.snapshot_restore_path(id, "a b/c d.txt", tgt_str, &defaults);
    assert!(
        restore_spaced().await.is_err(),
        "kopia does not create a file restore's missing parent directory"
    );
    std::fs::create_dir_all(
        std::path::Path::new(&restore_path_target(tgt_str, "a b/c d.txt"))
            .parent()
            .unwrap(),
    )
    .unwrap();
    restore_spaced()
        .await
        .expect("file restore once the parent exists");
    assert_eq!(std::fs::read(tgt.join("a b/c d.txt")).unwrap(), b"spaced\n");
}
