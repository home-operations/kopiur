use super::*;

// --- #686: statically-provisioned CSI sources (no StorageClass) ---

fn pv_with_csi(driver: Option<&str>) -> PersistentVolume {
    use k8s_openapi::api::core::v1::{
        CSIPersistentVolumeSource, HostPathVolumeSource, PersistentVolumeSpec,
    };
    let spec = match driver {
        Some(d) => PersistentVolumeSpec {
            csi: Some(CSIPersistentVolumeSource {
                driver: d.into(),
                volume_handle: "photos".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        None => PersistentVolumeSpec {
            host_path: Some(HostPathVolumeSource {
                path: "/data".into(),
                type_: None,
            }),
            ..Default::default()
        },
    };
    PersistentVolume {
        spec: Some(spec),
        ..Default::default()
    }
}

#[test]
fn source_storage_reads_the_driver_from_the_bound_pv() {
    // The reported case: no StorageClass, but a CSI-backed static PV.
    let pv = pv_with_csi(Some("zfs.csi.openebs.io"));
    let st = source_storage(None, Some(&pv), true);
    assert_eq!(st.driver.as_deref(), Some("zfs.csi.openebs.io"));
    assert!(!st.class_provisions_driver);
    // A placeholder class (`no-provisioner`) must not shadow the PV's real driver.
    let st = source_storage(Some("kubernetes.io/no-provisioner"), Some(&pv), true);
    assert_eq!(st.driver.as_deref(), Some("zfs.csi.openebs.io"));
    assert!(!st.class_provisions_driver);
    // A dynamically-provisioned volume: class and PV agree, so the class is copied.
    let st = source_storage(Some("zfs.csi.openebs.io"), Some(&pv), true);
    assert_eq!(st.driver.as_deref(), Some("zfs.csi.openebs.io"));
    assert!(st.class_provisions_driver);
}

#[test]
fn source_storage_falls_back_to_the_class_for_non_csi_pvs() {
    // In-tree (non-CSI) PV keeps the old class-provisioner behavior.
    let st = source_storage(
        Some("kubernetes.io/aws-ebs"),
        Some(&pv_with_csi(None)),
        true,
    );
    assert_eq!(st.driver.as_deref(), Some("kubernetes.io/aws-ebs"));
    assert!(st.class_provisions_driver);
    // Neither names a driver.
    let st = source_storage(None, Some(&pv_with_csi(None)), true);
    assert_eq!(st.driver, None);
    assert!(st.bound);
    assert_eq!(
        source_storage(None, Some(&pv_with_csi(Some(""))), true).driver,
        None
    );
    assert_eq!(source_storage(Some(""), None, true).driver, None);
    // Unbound.
    let st = source_storage(None, None, false);
    assert_eq!(st.driver, None);
    assert!(!st.bound);
}

#[test]
fn staged_class_plan_infers_only_when_the_source_class_cannot_serve() {
    let zfs = "zfs.csi.openebs.io";
    let static_src = storage(Some(zfs), false);
    assert_eq!(
        staged_class_plan(CopyMethod::Snapshot, false, &static_src),
        StagedClassPlan::Infer(zfs)
    );
    // Clone can't change class, so it fails fast instead of inferring.
    assert_eq!(
        staged_class_plan(CopyMethod::Clone, false, &static_src),
        StagedClassPlan::CloneNeedsSourceClass(zfs)
    );
    // An explicit override always wins (its own preflight already ran).
    for m in [CopyMethod::Snapshot, CopyMethod::Clone] {
        assert_eq!(
            staged_class_plan(m, true, &static_src),
            StagedClassPlan::AsConfigured
        );
    }
    // The source's class provisions the driver ⇒ copy it, unchanged behavior.
    assert_eq!(
        staged_class_plan(CopyMethod::Snapshot, false, &storage(Some(zfs), true)),
        StagedClassPlan::AsConfigured
    );
    // No CSI driver ⇒ reported separately as SourceNotCSIProvisioned.
    assert_eq!(
        staged_class_plan(CopyMethod::Snapshot, false, &storage(None, false)),
        StagedClassPlan::AsConfigured
    );
}

#[test]
fn a_pin_wins_over_every_plan() {
    let zfs = "zfs.csi.openebs.io";
    let plans = [
        StagedClassPlan::AsConfigured,
        StagedClassPlan::Infer(zfs),
        StagedClassPlan::CloneNeedsSourceClass(zfs),
    ];
    for plan in plans {
        // The staged PVC (immutable class) beats the Snapshot CR pin — e.g. the
        // source's missing class was recreated mid-run (AsConfigured now).
        assert_eq!(
            choose_staged_class(Some(pin("a", true)), Some(pin("b", true)), plan.clone()),
            StagedClassChoice::Pinned(pin("a", true))
        );
        // Before the staged PVC exists, the Snapshot CR pin covers the capture wait.
        assert_eq!(
            choose_staged_class(None, Some(pin("b", true)), plan.clone()),
            StagedClassChoice::Pinned(pin("b", true))
        );
        assert_eq!(
            choose_staged_class(None, None, plan.clone()),
            StagedClassChoice::Plan(plan)
        );
    }
}

#[test]
fn pins_are_read_from_the_staged_pvc_and_the_snapshot_cr() {
    let mut staged = override_test_source();
    assert_eq!(staged_pvc_pin(&staged), Some(pin("fast", false)));
    mark_staged_class_inferred(&mut staged, true);
    assert_eq!(staged_pvc_pin(&staged), Some(pin("fast", true)));
    staged.spec.as_mut().unwrap().storage_class_name = Some(String::new());
    assert_eq!(staged_pvc_pin(&staged), None);

    let mut meta = ObjectMeta::default();
    assert_eq!(snapshot_cr_pin(&meta), None);
    meta.annotations = Some(BTreeMap::from([(
        STAGED_CLASS_ANNOTATION.to_string(),
        "zfs".to_string(),
    )]));
    assert_eq!(snapshot_cr_pin(&meta), Some(pin("zfs", true)));
}

#[test]
fn marking_is_a_no_op_for_a_class_kopiur_did_not_pick() {
    let mut staged = override_test_source();
    mark_staged_class_inferred(&mut staged, false);
    assert!(!is_marked_inferred(&staged.metadata));
    assert!(!staged_pvc_observation(&staged).class_inferred);
    mark_staged_class_inferred(&mut staged, true);
    assert!(staged_pvc_observation(&staged).class_inferred);
}

#[test]
fn unbound_and_clone_messages_name_the_fix() {
    let msg = source_unbound_message("media", "photos");
    assert!(msg.contains("media/photos"));
    assert!(msg.contains("not bound"));
    assert!(!msg.contains("copyMethod: Direct"));
    let msg = clone_needs_source_class_message("media", "photos", "zfs.csi.openebs.io");
    assert!(msg.contains("zfs.csi.openebs.io"));
    assert!(msg.contains("spec.copyMethod: Snapshot"));
}

#[test]
fn source_class_name_treats_empty_as_none() {
    let mut pvc = override_test_source();
    assert_eq!(source_class_name(&pvc), Some("fast"));
    pvc.spec.as_mut().unwrap().storage_class_name = Some(String::new());
    assert_eq!(source_class_name(&pvc), None);
    pvc.spec.as_mut().unwrap().storage_class_name = None;
    assert_eq!(source_class_name(&pvc), None);
}

#[test]
fn infer_staged_class_picks_the_drivers_class() {
    let classes = vec![
        class("ceph-block", "rbd.csi.ceph.com", true),
        class("zfs", "zfs.csi.openebs.io", false),
    ];
    assert_eq!(
        infer_staged_class(&classes, "zfs.csi.openebs.io", "media", "photos"),
        Ok("zfs".to_string())
    );
}

#[test]
fn infer_staged_class_prefers_the_cluster_default_among_several() {
    let classes = vec![
        class("zfs-a", "zfs.csi.openebs.io", false),
        class("zfs-b", "zfs.csi.openebs.io", true),
    ];
    assert_eq!(
        infer_staged_class(&classes, "zfs.csi.openebs.io", "media", "photos"),
        Ok("zfs-b".to_string())
    );
}

#[test]
fn infer_staged_class_fails_with_the_override_fix() {
    let none = vec![class("ceph-block", "rbd.csi.ceph.com", true)];
    let (reason, msg) =
        infer_staged_class(&none, "zfs.csi.openebs.io", "media", "photos").unwrap_err();
    assert_eq!(reason, REASON_NO_STAGED_CLASS);
    assert!(msg.contains("media/photos"));
    assert!(msg.contains("zfs.csi.openebs.io"));
    assert!(msg.contains("spec.staging.storageClassName"));

    let many = vec![
        class("zfs-a", "zfs.csi.openebs.io", false),
        class("zfs-b", "zfs.csi.openebs.io", false),
    ];
    let (reason, msg) =
        infer_staged_class(&many, "zfs.csi.openebs.io", "media", "photos").unwrap_err();
    assert_eq!(reason, REASON_NO_STAGED_CLASS);
    assert!(msg.contains("zfs-a, zfs-b"));
    assert!(msg.contains("spec.staging.storageClassName"));
}

#[test]
fn inferred_class_lands_on_the_staged_pvc_and_keeps_other_overrides() {
    let mut source = override_test_source();
    source.spec.as_mut().unwrap().storage_class_name = None;
    let staging = StagingSpec {
        access_modes: vec![kopiur_api::common::PvcAccessMode::ReadOnlyMany],
        ..Default::default()
    };
    let eff = with_staged_class(Some(&staging), "zfs".into());
    let ds = data_source_for(CopyMethod::Snapshot, "photos", "photos-vs");
    let owner = k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference::default();
    let staged = build_staged_pvc("photos-src", "media", &source, ds, None, Some(&eff), owner);
    let spec = staged.spec.unwrap();
    assert_eq!(spec.storage_class_name.as_deref(), Some("zfs"));
    assert_eq!(
        spec.access_modes.as_deref(),
        Some(&["ReadOnlyMany".to_string()][..])
    );
    // No prior staging spec at all still yields the class.
    assert_eq!(
        with_staged_class(None, "zfs".into())
            .storage_class_name
            .as_deref(),
        Some("zfs")
    );
}
