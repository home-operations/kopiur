use super::*;

#[test]
fn restore_flags_absent_options_map_to_all_none() {
    // No `spec.options` set → every knob defaults, reproducing today's argv.
    let flags = restore_flags(&None);
    assert_eq!(flags.ignore_permission_errors, None);
    assert_eq!(flags.write_files_atomically, None);
    assert_eq!(flags.parallel, None);
    assert_eq!(flags.write_sparse_files, None);
    assert_eq!(flags.skip_owners, None);
    assert_eq!(flags.skip_permissions, None);
    assert_eq!(flags.skip_times, None);
    assert_eq!(flags.overwrite_files, None);
    assert_eq!(flags.overwrite_directories, None);
    assert_eq!(flags.overwrite_symlinks, None);
    assert_eq!(flags.ignore_errors, None);
    assert_eq!(flags.skip_existing, None);
    assert!(!flags.delete_extra);
}

#[test]
fn restore_flags_maps_every_options_field() {
    use kopiur_api::restore::RestoreOptions;
    let flags = restore_flags(&Some(RestoreOptions {
        enable_file_deletion: false,
        ignore_permission_errors: Some(true),
        write_files_atomically: Some(false),
        parallel: Some(6),
        write_sparse_files: Some(true),
        skip_owners: Some(false),
        skip_permissions: Some(true),
        skip_times: Some(false),
        overwrite_files: Some(true),
        overwrite_directories: Some(false),
        overwrite_symlinks: Some(true),
        ignore_errors: Some(false),
        skip_existing: Some(true),
    }));
    assert_eq!(flags.ignore_permission_errors, Some(true));
    assert_eq!(flags.write_files_atomically, Some(false));
    assert_eq!(flags.parallel, Some(6));
    assert_eq!(flags.write_sparse_files, Some(true));
    assert_eq!(flags.skip_owners, Some(false));
    assert_eq!(flags.skip_permissions, Some(true));
    assert_eq!(flags.skip_times, Some(false));
    assert_eq!(flags.overwrite_files, Some(true));
    assert_eq!(flags.overwrite_directories, Some(false));
    assert_eq!(flags.overwrite_symlinks, Some(true));
    assert_eq!(flags.ignore_errors, Some(false));
    assert_eq!(flags.skip_existing, Some(true));
    assert!(!flags.delete_extra);
}

#[test]
fn restore_flags_enable_file_deletion_regression() {
    // THE regression test for the confirmed bug: `enableFileDeletion: true` was
    // documented as "exact mirror" deletion, settable via CRD/CLI/migrate, but
    // consumed by nothing — the controller only ever read
    // ignore_permission_errors/write_files_atomically. This must now map
    // through to `delete_extra`, which `RestoreOp::restore_options()` turns
    // into `Some(true)` and `restore_args` turns into `--delete-extra`.
    use kopiur_api::restore::RestoreOptions;
    let flags = restore_flags(&Some(RestoreOptions {
        enable_file_deletion: true,
        ..Default::default()
    }));
    assert!(
        flags.delete_extra,
        "enableFileDeletion: true must set delete_extra on the mover work-spec"
    );

    // End-to-end through the mover's RestoreOp -> kopia client RestoreOptions ->
    // argv, proving the whole chain (not just this one hop).
    let op = RestoreOp {
        stdout: None,
        source: RestoreSelection::Snapshot("s".into()),
        target_path: "/data".into(),
        anchor: Default::default(),
        ignore_permission_errors: flags.ignore_permission_errors,
        write_files_atomically: flags.write_files_atomically,
        parallel: flags.parallel,
        write_sparse_files: flags.write_sparse_files,
        skip_owners: flags.skip_owners,
        skip_permissions: flags.skip_permissions,
        skip_times: flags.skip_times,
        overwrite_files: flags.overwrite_files,
        overwrite_directories: flags.overwrite_directories,
        overwrite_symlinks: flags.overwrite_symlinks,
        ignore_errors: flags.ignore_errors,
        skip_existing: flags.skip_existing,
        delete_extra: flags.delete_extra,
        paths: vec![],
        repository: None,
    };
    assert_eq!(op.restore_options().delete_extra, Some(true));
}

#[test]
fn selection_budget_fits_the_work_spec() {
    // A selection at the admission cap, every byte JSON-escaped to two bytes,
    // plus generous headroom for the rest of the restore work spec, must stay
    // under the pod's work-spec cap — or an admitted Restore could never start.
    const {
        assert!(
            2 * kopiur_api::validate::MAX_SELECTION_TOTAL_BYTES + 32 * 1024
                <= kopiur_mover::jobs::MAX_WORK_SPEC_BYTES
        );
    }
}

#[test]
fn restore_paths_carries_the_selection_onto_the_work_spec() {
    // #689: a dropped `spec.selection` would silently turn a one-file restore
    // into a FULL in-place restore of a live PVC. The controller glue must
    // carry every path verbatim and in order; absent means whole root.
    use kopiur_api::restore::PathSelection;
    use kopiur_mover::workspec::{RestoreScope, restore_scope};
    assert!(restore_paths(&None).is_empty());
    let paths = restore_paths(&Some(PathSelection {
        paths: vec!["docs/report.odt".into(), "music/album".into()],
    }));
    assert_eq!(paths, vec!["docs/report.odt", "music/album"]);

    let op = RestoreOp {
        stdout: None,
        source: RestoreSelection::Snapshot("s".into()),
        target_path: "/data".into(),
        anchor: Default::default(),
        ignore_permission_errors: None,
        write_files_atomically: None,
        parallel: None,
        write_sparse_files: None,
        skip_owners: None,
        skip_permissions: None,
        skip_times: None,
        overwrite_files: None,
        overwrite_directories: None,
        overwrite_symlinks: None,
        ignore_errors: None,
        skip_existing: None,
        delete_extra: false,
        paths: paths.clone(),
        repository: None,
    };
    assert_eq!(restore_scope(&op), RestoreScope::Paths(&paths));
    // ...and it is dispatched on the variant an older mover REJECTS, never on
    // `restore`, which a pre-#689 mover would run as a full restore (#704 review).
    let operation = kopiur_mover::workspec::restore_operation(op);
    assert_eq!(operation.kind_str(), "PartialRestore");
    let wire = serde_json::to_value(&operation).unwrap();
    assert_eq!(
        wire["partialRestore"]["paths"],
        serde_json::json!(["docs/report.odt", "music/album"])
    );
}
