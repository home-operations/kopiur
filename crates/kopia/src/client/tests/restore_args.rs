//! Restore verb args: tristates, flag sweeps, path-scoped restores, and the
//! snapshot path probe.

use super::*;

// --- verb arg builders ---

#[test]
fn restore_args_default_is_bare() {
    assert_eq!(
        restore_args("snap1", "/data", &RestoreOptions::default()),
        vec!["snapshot", "restore", "snap1", "/data"]
    );
}

#[test]
fn restore_path_args_scope_source_and_target_to_the_selected_path() {
    // #689 partial restore: `<id>/<rel>` -> `<target>/<rel>`, nothing else.
    assert_eq!(
        restore_path_args(
            "snap1",
            "docs/report.odt",
            "/data",
            &RestoreOptions::default()
        ),
        vec![
            "snapshot",
            "restore",
            "snap1/docs/report.odt",
            "/data/docs/report.odt"
        ]
    );
    // A trailing slash on the mount root never produces `//`.
    assert_eq!(
        restore_path_args("snap1", "music/album", "/data/", &RestoreOptions::default()),
        vec![
            "snapshot",
            "restore",
            "snap1/music/album",
            "/data/music/album"
        ]
    );
    // Spaces survive verbatim (argv, never a shell).
    assert_eq!(
        restore_path_args("s", "a b/c d.txt", "/data", &RestoreOptions::default()),
        vec!["snapshot", "restore", "s/a b/c d.txt", "/data/a b/c d.txt"]
    );
    // Every restore flag applies to a partial restore exactly as to a full one.
    let opts = RestoreOptions {
        delete_extra: Some(true),
        overwrite_files: Some(false),
        parallel: Some(2),
        ..Default::default()
    };
    assert_eq!(
        restore_path_args("s", "music", "/data", &opts),
        vec![
            "snapshot",
            "restore",
            "s/music",
            "/data/music",
            "--no-overwrite-files",
            "--delete-extra",
            "--parallel",
            "2"
        ]
    );
    assert_eq!(restore_path_target("/", "a/b"), "/a/b");
}

#[test]
fn snapshot_path_probe_classifies_kopia_ls_stderr() {
    let err = |tail: &str| KopiaError::NonZeroExit {
        args: "ls x".into(),
        code: Some(1),
        class: KopiaErrorClass::NotFound,
        stderr_tail: tail.into(),
    };
    assert_eq!(
        classify_snapshot_path_probe(err(
            "unable to get filesystem directory entry: abc/docs/report.odt is not a directory object"
        ))
        .unwrap(),
        SnapshotPathKind::NonDirectory
    );
    assert_eq!(
        classify_snapshot_path_probe(err(
            "unable to get filesystem directory entry: error reading directory: entry not found"
        ))
        .unwrap(),
        SnapshotPathKind::Missing
    );
    // A stale/unknown manifest id is NOT "missing path": it stays an error so the
    // mover can self-heal the id instead of blaming the user's selection.
    assert!(
        classify_snapshot_path_probe(err(
            "unable to get filesystem directory entry: entry not found \"docs\": parent is not a directory"
        ))
        .is_err()
    );
    assert!(classify_snapshot_path_probe(err("error connecting to repository")).is_err());
}

#[test]
fn restore_args_tristate_and_flags() {
    let opts = RestoreOptions {
        ignore_permission_errors: Some(false),
        write_files_atomically: Some(true),
        overwrite_files: Some(false),
        skip_existing: Some(true),
        parallel: Some(4),
        ..Default::default()
    };
    assert_eq!(
        restore_args("s", "/t", &opts),
        vec![
            "snapshot",
            "restore",
            "s",
            "/t",
            "--no-ignore-permission-errors",
            "--write-files-atomically",
            "--no-overwrite-files",
            "--skip-existing",
            "--parallel",
            "4"
        ]
    );
}

#[test]
fn restore_args_m2_flag_sweep_all_new_tristates_and_delete_extra() {
    // M2 flag sweep (issue #216 gap analysis): every new tri-state, in the
    // `Some(false)` → `--no-*` form, plus `delete_extra` — the
    // `enableFileDeletion` bug-fix's client-layer regression guard.
    let opts = RestoreOptions {
        overwrite_directories: Some(false),
        overwrite_symlinks: Some(false),
        write_sparse_files: Some(false),
        skip_owners: Some(false),
        skip_permissions: Some(false),
        skip_times: Some(false),
        ignore_errors: Some(false),
        delete_extra: Some(false),
        ..Default::default()
    };
    assert_eq!(
        restore_args("s", "/t", &opts),
        vec![
            "snapshot",
            "restore",
            "s",
            "/t",
            "--no-overwrite-directories",
            "--no-overwrite-symlinks",
            "--no-write-sparse-files",
            "--no-skip-owners",
            "--no-skip-permissions",
            "--no-skip-times",
            "--no-ignore-errors",
            "--no-delete-extra",
        ]
    );

    // The `Some(true)` form emits the bare (non-negated) flag — this is the
    // regression test for the `enableFileDeletion` bug: today's code has NO
    // path that can ever produce `--delete-extra` on argv.
    let all_true = RestoreOptions {
        overwrite_directories: Some(true),
        overwrite_symlinks: Some(true),
        write_sparse_files: Some(true),
        skip_owners: Some(true),
        skip_permissions: Some(true),
        skip_times: Some(true),
        ignore_errors: Some(true),
        skip_existing: Some(true),
        delete_extra: Some(true),
        ..Default::default()
    };
    let argv = restore_args("s", "/t", &all_true);
    for flag in [
        "--overwrite-directories",
        "--overwrite-symlinks",
        "--write-sparse-files",
        "--skip-owners",
        "--skip-permissions",
        "--skip-times",
        "--ignore-errors",
        "--skip-existing",
        "--delete-extra",
    ] {
        assert!(
            argv.contains(&flag.to_string()),
            "{flag} missing in {argv:?}"
        );
    }

    // All-`None` (the zero-value default) is byte-for-byte identical to the
    // pre-M2 bare argv (no dormant knob sneaks a flag in when nothing was set).
    assert_eq!(
        restore_args("s", "/t", &RestoreOptions::default()),
        vec!["snapshot", "restore", "s", "/t"]
    );
}
