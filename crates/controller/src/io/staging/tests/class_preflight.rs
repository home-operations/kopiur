use super::*;

// --- staged_class_preflight: fail fast on a missing / wrong-driver override ---

#[test]
fn staged_class_preflight_passes_matching_and_unknown_source_driver() {
    // Same driver → no complaint.
    assert_eq!(
        staged_class_preflight(
            "cephfs-shallow",
            Some("cephfs.csi.ceph.com"),
            Some("cephfs.csi.ceph.com")
        ),
        None
    );
    // Unknown source driver (e.g. Clone from a classless PVC) → can't compare,
    // don't block; a real mismatch then surfaces at the bind deadline.
    assert_eq!(
        staged_class_preflight("cephfs-shallow", Some("cephfs.csi.ceph.com"), None),
        None
    );
}

#[test]
fn staged_class_preflight_rejects_missing_class_and_wrong_driver() {
    let (reason, msg) = staged_class_preflight("nope", None, Some("cephfs.csi.ceph.com")).unwrap();
    assert_eq!(reason, REASON_STAGED_CLASS_NOT_FOUND);
    assert!(msg.contains("`nope`"), "{msg}");
    assert!(msg.contains("does not exist"), "{msg}");

    let (reason, msg) = staged_class_preflight(
        "ebs-class",
        Some("ebs.csi.aws.com"),
        Some("cephfs.csi.ceph.com"),
    )
    .unwrap();
    assert_eq!(reason, REASON_STAGED_CLASS_MISMATCH);
    assert!(msg.contains("ebs.csi.aws.com"), "{msg}");
    assert!(msg.contains("cephfs.csi.ceph.com"), "{msg}");
    assert!(
        msg.contains("would never bind"),
        "the why must be spelled out: {msg}"
    );
}

// --- cleanup_plan ---

#[test]
fn cleanup_plan_only_reclaims_a_bound_pv() {
    let mut pvc = PersistentVolumeClaim {
        spec: Some(PersistentVolumeClaimSpec {
            volume_name: Some("pv-123".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(cleanup_plan(&pvc).reclaim_pv.as_deref(), Some("pv-123"));
    // Unbound (no volumeName) → nothing to reclaim.
    pvc.spec.as_mut().unwrap().volume_name = None;
    assert_eq!(cleanup_plan(&pvc).reclaim_pv, None);
}

// --- Failed message text: what/why/fix + the copyMethod-defaulted pointer ---

#[test]
fn stack_missing_message_names_driver_and_default_pointer() {
    let msg = stack_missing_message("ebs.csi.aws.com");
    assert!(
        msg.contains("VolumeSnapshotClass API"),
        "should say what's missing: {msg}"
    );
    assert!(
        msg.contains("external-snapshotter"),
        "should say the fix (install the stack): {msg}"
    );
    assert!(
        msg.contains("driver `ebs.csi.aws.com`"),
        "should name the source's driver: {msg}"
    );
    assert!(
        msg.contains("copyMethod defaulted to Snapshot as of this release"),
        "should explain the new default: {msg}"
    );
    assert!(
        msg.contains("set spec.copyMethod: Direct on the SnapshotPolicy"),
        "should give the exact fix: {msg}"
    );
}

#[test]
fn source_not_csi_message_has_default_pointer() {
    let msg = source_not_csi_message("backups", "app-data");
    assert!(msg.contains("backups/app-data"));
    assert!(msg.contains("is not a CSI volume"));
    assert!(msg.contains("spec.csi.driver"));
    assert!(msg.contains("copyMethod defaulted to Snapshot as of this release"));
}

#[test]
fn source_pvc_not_found_message_has_default_pointer() {
    let msg = source_pvc_not_found_message("backups", "app-data", CopyMethod::Snapshot);
    assert!(msg.contains("backups/app-data"));
    assert!(msg.contains("was not found"));
    assert!(msg.contains("copyMethod defaulted to Snapshot as of this release"));
}

#[test]
fn explicit_class_not_found_message_has_default_pointer() {
    let msg = explicit_class_not_found_message("csi-missing", "ebs.csi.aws.com");
    assert!(msg.contains("volumeSnapshotClassName `csi-missing` does not exist"));
    assert!(msg.contains("driver `ebs.csi.aws.com`"));
    assert!(msg.contains("copyMethod defaulted to Snapshot as of this release"));
}

#[test]
fn no_class_for_driver_message_has_default_pointer() {
    let msg = no_class_for_driver_message("zfs.csi.openebs.io");
    assert!(msg.contains("no VolumeSnapshotClass has driver `zfs.csi.openebs.io`"));
    assert!(msg.contains(DEFAULT_CLASS_ANNOTATION));
    assert!(msg.contains("copyMethod defaulted to Snapshot as of this release"));
}

// --- class_info_from: the one CSI class reader (VS + VGS classes) ----------

#[test]
fn class_info_from_reads_driver_and_strict_default_annotation() {
    let class = |annotation: Option<&str>| -> DynamicObject {
        let mut meta = serde_json::json!({ "name": "c" });
        if let Some(v) = annotation {
            meta["annotations"] = serde_json::json!({ DEFAULT_CLASS_ANNOTATION: v });
        }
        serde_json::from_value(serde_json::json!({
            "apiVersion": "snapshot.storage.k8s.io/v1",
            "kind": "VolumeSnapshotClass",
            "metadata": meta,
            "driver": "rbd.csi.ceph.com",
        }))
        .unwrap()
    };
    let info = class_info_from(&class(Some("true")), DEFAULT_CLASS_ANNOTATION);
    assert_eq!(info.name, "c");
    assert_eq!(info.driver, "rbd.csi.ceph.com");
    assert!(info.is_default);
    for other in [Some("True"), Some("yes"), Some(""), None] {
        assert!(
            !class_info_from(&class(other), DEFAULT_CLASS_ANNOTATION).is_default,
            "{other:?}"
        );
    }
    // The annotation key is the caller's: a group class reads its own key.
    assert!(!class_info_from(&class(Some("true")), "other/is-default-class").is_default);
}
