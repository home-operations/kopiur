//! The restore op: round trips, the resolve source, option mapping, old
//! wire decoding, and partial restore paths (#704).

use super::*;

#[test]
fn restore_roundtrip() {
    let spec = MoverWorkSpec {
        version: 2,
        operation: Operation::Restore(RestoreOp {
            stdout: None,
            source: RestoreSelection::Snapshot("abc123".into()),
            target_path: "/data".into(),
            anchor: SnapshotAnchor {
                source_path: "/pvc/db".into(),
                start_time: Some("2026-06-19T05:54:19Z".into()),
                username: None,
                hostname: None,
            },
            ignore_permission_errors: Some(true),
            write_files_atomically: Some(false),
            parallel: Some(4),
            write_sparse_files: Some(true),
            skip_owners: Some(false),
            skip_permissions: Some(true),
            skip_times: Some(false),
            overwrite_files: Some(true),
            overwrite_directories: Some(false),
            overwrite_symlinks: Some(true),
            ignore_errors: Some(false),
            skip_existing: Some(true),
            delete_extra: true,
            paths: vec![],
            repository: None,
        }),
        identity: sample_identity(),
        repository: DirectConnect::S3 {
            bucket: "backups".into(),
            endpoint: Some("https://minio.local".into()),
            prefix: Some("kopiur/".into()),
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            ca_bundle_pem: None,
        }
        .into(),
        target_ref: TargetRef {
            kind: "Restore".into(),
            ..sample_target()
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions {
            progress_interval_secs: 10,
            operation_timeout_secs: Some(3600),
        },
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "Restore");
    // The externally-tagged source serializes under its own camelCase key.
    let v = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["operation"]["restore"]["source"]["snapshot"], "abc123");
    // M2 flag sweep: every new leaf field reaches the wire, camelCased.
    let restore = &v["operation"]["restore"];
    assert_eq!(restore["parallel"], 4);
    assert_eq!(restore["writeSparseFiles"], true);
    assert_eq!(restore["skipOwners"], false);
    assert_eq!(restore["skipPermissions"], true);
    assert_eq!(restore["skipTimes"], false);
    assert_eq!(restore["overwriteFiles"], true);
    assert_eq!(restore["overwriteDirectories"], false);
    assert_eq!(restore["overwriteSymlinks"], true);
    assert_eq!(restore["ignoreErrors"], false);
    assert_eq!(restore["skipExisting"], true);
    assert_eq!(restore["deleteExtra"], true);
    // Controller-glue guard: every field reaches the kopia client's options —
    // no dormant plumbing (the M2 gap-sweep bug class).
    if let Operation::Restore(op) = &spec.operation {
        assert_eq!(
            op.restore_options(),
            kopiur_kopia::RestoreOptions {
                ignore_permission_errors: Some(true),
                write_files_atomically: Some(false),
                parallel: Some(4),
                write_sparse_files: Some(true),
                skip_owners: Some(false),
                skip_permissions: Some(true),
                skip_times: Some(false),
                overwrite_files: Some(true),
                overwrite_directories: Some(false),
                overwrite_symlinks: Some(true),
                ignore_errors: Some(false),
                skip_existing: Some(true),
                delete_extra: Some(true),
            }
        );
    } else {
        panic!("expected restore op");
    }
}

#[test]
fn restore_resolve_source_roundtrips_and_wire_shape() {
    // The in-Job (object-store) path: an unresolved selector instead of an id.
    let spec = MoverWorkSpec {
        version: 2,
        operation: Operation::Restore(RestoreOp {
            stdout: None,
            source: RestoreSelection::Resolve(RestoreSelector {
                username: "restore".into(),
                hostname: "prod".into(),
                source_path: Some("/pvc/db".into()),
                as_of: Some("2026-06-19T05:54:19Z".into()),
                offset: 0,
                on_missing: kopiur_api::restore::OnMissingSnapshot::Continue,
                wait_deadline: Some("2026-06-19T06:00:00Z".into()),
            }),
            target_path: "/data".into(),
            anchor: SnapshotAnchor::default(),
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
            paths: vec![],
            repository: None,
        }),
        identity: sample_identity(),
        repository: DirectConnect::S3 {
            bucket: "backups".into(),
            endpoint: None,
            prefix: None,
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            ca_bundle_pem: None,
        }
        .into(),
        target_ref: TargetRef {
            kind: "Restore".into(),
            ..sample_target()
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    let v = serde_json::to_value(&spec).unwrap();
    let sel = &v["operation"]["restore"]["source"]["resolve"];
    assert_eq!(sel["username"], "restore");
    assert_eq!(sel["offset"], 0);
    assert_eq!(sel["onMissing"], "Continue");
    assert_eq!(sel["waitDeadline"], "2026-06-19T06:00:00Z");
}

#[test]
fn restore_op_maps_options_and_defaults_absent() {
    // Options present → mapped onto the kopia client options.
    let op = RestoreOp {
        stdout: None,
        source: RestoreSelection::Snapshot("s".into()),
        target_path: "/data".into(),
        anchor: SnapshotAnchor::default(),
        ignore_permission_errors: Some(false),
        write_files_atomically: Some(true),
        parallel: Some(2),
        write_sparse_files: None,
        skip_owners: None,
        skip_permissions: None,
        skip_times: Some(true),
        overwrite_files: None,
        overwrite_directories: None,
        overwrite_symlinks: None,
        ignore_errors: None,
        skip_existing: None,
        delete_extra: true,
        paths: vec![],
        repository: None,
    };
    let opts = op.restore_options();
    assert_eq!(opts.ignore_permission_errors, Some(false));
    assert_eq!(opts.write_files_atomically, Some(true));
    assert_eq!(opts.parallel, Some(2));
    assert_eq!(opts.skip_times, Some(true));
    // Regression guard: `enableFileDeletion`/`delete_extra: true` must map to
    // `Some(true)` — the exact bug this milestone fixes.
    assert_eq!(opts.delete_extra, Some(true));

    // A wire payload with just the source + path still deserializes (option/anchor
    // fields default), mapping to kopia defaults (None/empty).
    let json = r#"{"source":{"snapshot":"s"},"targetPath":"/data"}"#;
    let parsed: RestoreOp = serde_json::from_str(json).unwrap();
    assert_eq!(parsed.ignore_permission_errors, None);
    assert_eq!(parsed.restore_options().write_files_atomically, None);
    assert!(parsed.anchor.is_empty());
    assert!(!parsed.delete_extra);
    assert_eq!(parsed.restore_options().delete_extra, None);
}

#[test]
fn restore_op_old_wire_decodes_with_m2_fields_defaulted() {
    // M2 flag sweep: a work-spec ConfigMap written before this milestone's
    // fields existed (just source/targetPath/anchor/the original two options)
    // must still decode — `#[serde(default)]` on every new field is the guard.
    let legacy = serde_json::json!({
        "source": { "snapshot": "s" },
        "targetPath": "/data",
        "ignorePermissionErrors": true,
        "writeFilesAtomically": false,
    });
    let op: RestoreOp = serde_json::from_value(legacy).expect("legacy restore op decodes");
    assert_eq!(op.ignore_permission_errors, Some(true));
    assert_eq!(op.write_files_atomically, Some(false));
    assert_eq!(op.parallel, None);
    assert_eq!(op.write_sparse_files, None);
    assert_eq!(op.skip_owners, None);
    assert_eq!(op.skip_permissions, None);
    assert_eq!(op.skip_times, None);
    assert_eq!(op.overwrite_files, None);
    assert_eq!(op.overwrite_directories, None);
    assert_eq!(op.overwrite_symlinks, None);
    assert_eq!(op.ignore_errors, None);
    assert_eq!(op.skip_existing, None);
    assert!(!op.delete_extra);
    // All-None/false new fields reproduce today's RestoreOptions exactly.
    assert_eq!(
        op.restore_options(),
        kopiur_kopia::RestoreOptions {
            ignore_permission_errors: Some(true),
            write_files_atomically: Some(false),
            ..Default::default()
        }
    );
}

#[test]
fn restore_op_paths_round_trip_and_resolve_the_scope() {
    // #689 partial restore. Older work-spec JSON (no `paths`) is a whole-root
    // restore; a selection round-trips under `paths` and resolves to
    // `RestoreScope::Paths`.
    let legacy: RestoreOp =
        serde_json::from_str(r#"{"source":{"snapshot":"s"},"targetPath":"/data"}"#).unwrap();
    assert_eq!(restore_scope(&legacy), RestoreScope::WholeRoot);
    assert!(
        serde_json::to_value(&legacy)
            .unwrap()
            .get("paths")
            .is_none(),
        "an empty selection is omitted from the wire"
    );

    let selected = RestoreOp {
        paths: vec!["docs/report.odt".into(), "music/album".into()],
        ..legacy
    };
    let wire = serde_json::to_value(&selected).unwrap();
    assert_eq!(
        wire["paths"],
        serde_json::json!(["docs/report.odt", "music/album"])
    );
    let back: RestoreOp = serde_json::from_value(wire).unwrap();
    assert_eq!(back, selected);
    assert_eq!(
        restore_scope(&back),
        RestoreScope::Paths(&["docs/report.odt".to_string(), "music/album".to_string()])
    );
}

/// A minimal restore op for the #704-review tests.
fn bare_restore_op(paths: &[&str]) -> RestoreOp {
    serde_json::from_value(serde_json::json!({
        "source": { "snapshot": "k1" },
        "targetPath": "/data",
        "paths": paths,
    }))
    .unwrap()
}

#[test]
fn a_partial_restore_rides_its_own_operation_variant() {
    // #704 review: an older mover (pinned image) ignores unknown FIELDS, so a
    // partial restore carried as `restore` + `paths` would silently become a
    // FULL in-place restore there. It must travel under a distinct variant key.
    let partial = restore_operation(bare_restore_op(&["docs/report.odt"]));
    assert_eq!(partial.kind_str(), "PartialRestore");
    let wire = serde_json::to_value(&partial).unwrap();
    assert!(wire.get("partialRestore").is_some(), "{wire}");
    assert!(wire.get("restore").is_none(), "{wire}");

    // A whole-root restore keeps the old key, so every mover still runs it.
    let whole = restore_operation(bare_restore_op(&[]));
    assert_eq!(whole.kind_str(), "Restore");
    assert!(
        serde_json::to_value(&whole)
            .unwrap()
            .get("restore")
            .is_some()
    );
}

#[test]
fn a_mover_that_predates_partial_restore_fails_closed_on_one() {
    // What a pre-#689 mover's `Operation` looks like on the wire: externally
    // tagged, camelCase, no `partialRestore` variant, no `deny_unknown_fields`.
    // (Modelled locally because the old binary is not linkable here.)
    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    enum LegacyOperation {
        Snapshot(serde_json::Value),
        Restore(serde_json::Value),
    }
    let partial = serde_json::to_value(restore_operation(bare_restore_op(&["a/b"]))).unwrap();
    let err = serde_json::from_value::<LegacyOperation>(partial).unwrap_err();
    assert!(err.to_string().contains("unknown variant"), "{err}");
    // ...whereas the whole-root restore it has always understood still parses.
    let whole = serde_json::to_value(restore_operation(bare_restore_op(&[]))).unwrap();
    assert!(serde_json::from_value::<LegacyOperation>(whole).is_ok());

    // And THIS mover fails closed on an operation newer than itself, too: an
    // unknown variant is a parse error, never a silently-defaulted run.
    let spec_with = |operation: serde_json::Value| {
        serde_json::json!({
            "version": 3,
            "operation": operation,
            "identity": { "username": "u", "hostname": "h", "sourcePath": "/p" },
            "repository": { "filesystem": { "path": "/repo" } },
            "targetRef": { "apiVersion": "v", "kind": "Restore", "name": "n", "namespace": "ns" },
        })
    };
    // Control: the same spec with an operation this mover knows parses fine...
    let known = serde_json::to_value(restore_operation(bare_restore_op(&["a"]))).unwrap();
    assert!(serde_json::from_value::<MoverWorkSpec>(spec_with(known)).is_ok());
    // ...so the failure below is the unknown operation, and nothing else.
    let err = serde_json::from_value::<MoverWorkSpec>(spec_with(
        serde_json::json!({ "someFutureOp": { "paths": ["a"] } }),
    ))
    .unwrap_err();
    assert!(err.to_string().contains("unknown variant"), "{err}");
}

#[test]
fn a_partial_restore_without_paths_or_into_a_stream_is_rejected() {
    // Defensive: a `partialRestore` that would restore everything (no paths),
    // or that targets a stream, is a malformed work spec, not a whole-root run.
    assert_eq!(partial_restore_problem(&bare_restore_op(&["a"])), None);
    assert!(partial_restore_problem(&bare_restore_op(&[])).is_some());
    let mut streamed = bare_restore_op(&["a"]);
    streamed.stdout = Some(StreamExecSpec {
        namespace: "ns".into(),
        pod_selector: "app=pg".into(),
        container: None,
        command: vec!["psql".into()],
        file_name: "a".into(),
        timeout_seconds: 60,
    });
    assert!(partial_restore_problem(&streamed).is_some());
}
