use super::*;

#[test]
fn restore_backup_ref_roundtrip_matches_adr_shape() {
    // Mirrors ADR-0001 §3.6 / §5.3.
    let yaml = r#"
source:
  snapshotRef: { name: postgres-data-20260524-021300, namespace: billing }
target:
  pvc:
    name: postgres-data-restored
    storageClassName: fast-ssd
    capacity: 100Gi
    accessModes: [ReadWriteOnce]
options:
  enableFileDeletion: false
  ignorePermissionErrors: true
  writeFilesAtomically: true
policy:
  onMissingSnapshot: Fail
  waitTimeout: 5m
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    assert_eq!(spec.source.kind_str(), "SnapshotRef");
    match &spec.source {
        RestoreSource::SnapshotRef(r) => {
            assert_eq!(r.name, "postgres-data-20260524-021300");
            assert_eq!(r.namespace.as_deref(), Some("billing"));
        }
        other => panic!("expected SnapshotRef, got {}", other.kind_str()),
    }
    let target = &spec.target;
    assert_eq!(target.kind_str(), "Pvc");
    match target {
        RestoreTarget::Pvc(t) => {
            assert_eq!(t.name, "postgres-data-restored");
            assert_eq!(t.access_modes, vec![PvcAccessMode::ReadWriteOnce]);
        }
        other => panic!("expected Pvc, got {}", other.kind_str()),
    }
    assert_eq!(
        spec.policy.as_ref().unwrap().on_missing_snapshot,
        Some(OnMissingSnapshot::Fail)
    );

    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: RestoreSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn restore_selection_paths_parse_the_cluster_way_and_round_trip() {
    // #689 partial in-place restore: `spec.selection.paths` is a sub-object
    // (not a leaf on `options`) so future selection knobs slot in beside it.
    let yaml = r#"
source:
  snapshotRef: { name: samba-20261105063900-pvc-mp3 }
target:
  pvcRef: { name: mp3 }
selection:
  paths:
    - docs/report.odt
    - music/album
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    assert_eq!(
        spec.selection,
        Some(PathSelection {
            paths: vec!["docs/report.odt".into(), "music/album".into()],
        })
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(
        json["selection"]["paths"],
        serde_json::json!(["docs/report.odt", "music/album"])
    );
    let reparsed: RestoreSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent selection stays absent on the wire (whole-root restore, unchanged).
    let whole: RestoreSpec =
        from_yaml("source: { snapshotRef: { name: s } }\ntarget: { pvcRef: { name: p } }\n");
    assert_eq!(whole.selection, None);
    assert!(
        serde_json::to_value(&whole)
            .unwrap()
            .get("selection")
            .is_none()
    );
}

#[test]
fn restore_options_full_flag_sweep_roundtrip() {
    // M2 flag sweep: every new `options` knob round-trips through the cluster's
    // YAML → serde_json::Value → typed path.
    let yaml = r#"
source: { snapshotRef: { name: b } }
target: { pvcRef: { name: d } }
options:
  enableFileDeletion: true
  ignorePermissionErrors: false
  writeFilesAtomically: true
  parallel: 4
  writeSparseFiles: true
  skipOwners: true
  skipPermissions: false
  skipTimes: true
  overwriteFiles: false
  overwriteDirectories: false
  overwriteSymlinks: true
  ignoreErrors: false
  skipExisting: true
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    let o = spec.options.as_ref().expect("options set");
    assert!(o.enable_file_deletion);
    assert_eq!(o.ignore_permission_errors, Some(false));
    assert_eq!(o.write_files_atomically, Some(true));
    assert_eq!(o.parallel, Some(4));
    assert_eq!(o.write_sparse_files, Some(true));
    assert_eq!(o.skip_owners, Some(true));
    assert_eq!(o.skip_permissions, Some(false));
    assert_eq!(o.skip_times, Some(true));
    assert_eq!(o.overwrite_files, Some(false));
    assert_eq!(o.overwrite_directories, Some(false));
    assert_eq!(o.overwrite_symlinks, Some(true));
    assert_eq!(o.ignore_errors, Some(false));
    assert_eq!(o.skip_existing, Some(true));

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["options"]["parallel"], 4);
    assert_eq!(json["options"]["skipExisting"], true);
    let reparsed: RestoreSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn restore_options_omits_unset_leaf_fields() {
    // A minimal `options` block that only sets `enableFileDeletion` must not
    // serialize the other (unset) knobs.
    let yaml = r#"
source: { snapshotRef: { name: b } }
target: { pvcRef: { name: d } }
options:
  enableFileDeletion: true
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    let json = serde_json::to_value(&spec).unwrap();
    let opts_json = &json["options"];
    assert_eq!(opts_json["enableFileDeletion"], true);
    for key in [
        "ignorePermissionErrors",
        "writeFilesAtomically",
        "parallel",
        "writeSparseFiles",
        "skipOwners",
        "skipPermissions",
        "skipTimes",
        "overwriteFiles",
        "overwriteDirectories",
        "overwriteSymlinks",
        "ignoreErrors",
        "skipExisting",
    ] {
        assert!(opts_json.get(key).is_none(), "{key} should be absent");
    }
}

#[test]
fn restore_mover_and_failure_policy_roundtrip() {
    // Restore carries the same mover surface a backup gets (resources +
    // securityContext for UID/GID match + cache) plus a failurePolicy.
    let yaml = r#"
source: { snapshotRef: { name: app-data-backup } }
target: { pvcRef: { name: app-data-restored } }
mover:
  resources:
    requests: { cpu: 250m, memory: 512Mi }
    limits: { cpu: "2", memory: 4Gi }
  cache:
    capacity: 16Gi
    storageClassName: fast-ssd
  securityContext:
    runAsUser: 1000
    runAsGroup: 1000
    runAsNonRoot: true
    allowPrivilegeEscalation: false
    capabilities: { drop: ["ALL"] }
    seccompProfile: { type: RuntimeDefault }
  podSecurityContext:
    fsGroup: 1000
    fsGroupChangePolicy: OnRootMismatch
failurePolicy:
  backoffLimit: 4
  activeDeadlineSeconds: 3600
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    let mover = spec.mover.as_ref().expect("mover");
    assert!(mover.resources.is_some());
    assert_eq!(
        mover.cache.as_ref().and_then(|c| c.capacity.as_deref()),
        Some("16Gi")
    );
    assert_eq!(
        mover.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000)
    );
    // fsGroup is carried on the pod-level securityContext (makes a fresh restore
    // volume group-writable for an unprivileged mover).
    assert_eq!(
        mover.pod_security_context.as_ref().and_then(|p| p.fs_group),
        Some(1000)
    );
    // A hardened non-root container + fsGroup is NOT privileged: the gate lets it run.
    assert!(!mover.requires_privilege());
    let fp = spec.failure_policy.as_ref().expect("failurePolicy");
    assert_eq!(fp.backoff_limit, Some(4));
    assert_eq!(fp.active_deadline_seconds, Some(3600));

    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: RestoreSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn restore_mover_root_context_is_privileged() {
    // `runAsUser: 0` on a restore mover trips the same privileged-mover gate as a
    // backup — the controller refuses it unless the namespace opts in.
    let yaml = r#"
source: { snapshotRef: { name: app-data-backup } }
target: { pvcRef: { name: app-data-restored } }
mover:
  securityContext:
    runAsUser: 0
    runAsNonRoot: false
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    assert!(spec.mover.as_ref().unwrap().requires_privilege());
}
