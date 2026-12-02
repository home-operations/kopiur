use super::*;

// --- data_source_for ---

#[test]
fn data_source_snapshot_vs_clone() {
    let snap = data_source_for(CopyMethod::Snapshot, "src", "vs");
    assert_eq!(snap.api_group.as_deref(), Some(SNAPSHOT_GROUP));
    assert_eq!(snap.kind, "VolumeSnapshot");
    assert_eq!(snap.name, "vs");
    let clone = data_source_for(CopyMethod::Clone, "src", "vs");
    assert_eq!(clone.api_group, None);
    assert_eq!(clone.kind, "PersistentVolumeClaim");
    assert_eq!(clone.name, "src");
}

// --- staged_pvc_size: max(restoreSize, source) with restoreSize 0/absent ---

#[test]
fn staged_size_takes_the_larger() {
    assert_eq!(
        staged_pvc_size(Some("20Gi"), Some("10Gi")).as_deref(),
        Some("20Gi")
    );
    assert_eq!(
        staged_pvc_size(Some("5Gi"), Some("10Gi")).as_deref(),
        Some("10Gi")
    );
    // restoreSize 0/absent → fall back to source.
    assert_eq!(
        staged_pvc_size(Some("0"), Some("10Gi")).as_deref(),
        Some("10Gi")
    );
    assert_eq!(staged_pvc_size(None, Some("10Gi")).as_deref(), Some("10Gi"));
    // Neither known → let the provisioner default.
    assert_eq!(staged_pvc_size(None, None), None);
}

#[test]
fn staged_pvc_size_prefers_larger_decimal_restore_size() {
    // The old hand parser read `1.5Gi` as 0 and picked the smaller source
    // request, undersizing the staged PVC below restoreSize (CTL-A-8).
    assert_eq!(
        staged_pvc_size(Some("1.5Gi"), Some("1Gi")).as_deref(),
        Some("1.5Gi")
    );
    assert_eq!(
        staged_pvc_size(Some("2e10"), Some("10Gi")).as_deref(),
        Some("2e10")
    );
}

// --- build_staged_pvc copies source shape + dataSource ---

#[test]
fn staged_pvc_copies_source_and_sets_data_source() {
    let source = PersistentVolumeClaim {
        spec: Some(PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".into()]),
            storage_class_name: Some("fast".into()),
            volume_mode: Some("Filesystem".into()),
            resources: Some(VolumeResourceRequirements {
                requests: Some(BTreeMap::from([(
                    "storage".into(),
                    Quantity("10Gi".into()),
                )])),
                limits: None,
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let ds = data_source_for(CopyMethod::Snapshot, "src", "vs");
    let owner = k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference::default();
    // Regression pin: no staging overrides ⇒ the source's shape is copied verbatim.
    let staged = build_staged_pvc("db-src", "ns", &source, ds, Some("0"), None, owner);
    let spec = staged.spec.unwrap();
    assert_eq!(
        spec.access_modes.as_deref(),
        Some(["ReadWriteOnce".to_string()].as_slice())
    );
    assert_eq!(spec.storage_class_name.as_deref(), Some("fast"));
    assert_eq!(spec.volume_mode.as_deref(), Some("Filesystem"));
    // restoreSize 0 → falls back to the source's 10Gi request.
    assert_eq!(
        spec.resources
            .unwrap()
            .requests
            .unwrap()
            .get("storage")
            .unwrap()
            .0,
        "10Gi"
    );
    let ds = spec.data_source.unwrap();
    assert_eq!(ds.kind, "VolumeSnapshot");
    assert_eq!(ds.name, "vs");
}

// --- staging applicability ordering ------------------------------------

#[test]
fn nfs_source_is_not_applicable_even_on_a_namespaced_install() {
    // The bug this reorder fixes. The namespaced-install refusal used to run
    // BEFORE the source-shape checks, so an NFS-source policy under the
    // DEFAULTED `copyMethod: Snapshot` failed terminally on a namespaced
    // install — for a source that never needed a cluster-scoped read.
    assert_eq!(
        staging_applicability(CopyMethod::Snapshot, None, true),
        StagingApplicability::NotApplicable
    );
    assert_eq!(
        staging_applicability(CopyMethod::Clone, None, true),
        StagingApplicability::NotApplicable
    );
}

#[test]
fn direct_is_not_applicable_regardless_of_scope_or_source() {
    for namespaced in [true, false] {
        assert_eq!(
            staging_applicability(CopyMethod::Direct, Some("data"), namespaced),
            StagingApplicability::NotApplicable
        );
        assert_eq!(
            staging_applicability(CopyMethod::Direct, None, namespaced),
            StagingApplicability::NotApplicable
        );
    }
}

#[test]
fn a_pvc_source_on_a_namespaced_install_still_needs_cluster_scope() {
    // The gate is not removed, only moved: a source that genuinely needs the
    // cluster-scoped StorageClass / VolumeSnapshotClass / PersistentVolume
    // reads must still be refused with the actionable message rather than
    // wedging the reconcile on retried 403s.
    assert_eq!(
        staging_applicability(CopyMethod::Snapshot, Some("data"), true),
        StagingApplicability::ClusterScopeRequired
    );
}

#[test]
fn a_pvc_source_on_a_cluster_install_proceeds() {
    assert_eq!(
        staging_applicability(CopyMethod::Snapshot, Some("data"), false),
        StagingApplicability::Proceed {
            source_name: "data"
        }
    );
}

#[test]
fn staged_pvc_honors_staging_overrides() {
    use kopiur_api::common::PvcAccessMode;
    let owner = k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference::default();
    let source = override_test_source();

    // Both overrides set — the CephFS shallow-clone recipe.
    let staging = StagingSpec {
        storage_class_name: Some("cephfs-shallow".into()),
        access_modes: vec![PvcAccessMode::ReadOnlyMany],
        ..Default::default()
    };
    let ds = data_source_for(CopyMethod::Snapshot, "src", "vs");
    let staged = build_staged_pvc("db-src", "ns", &source, ds, None, Some(&staging), owner);
    let spec = staged.spec.as_ref().unwrap();
    assert_eq!(spec.storage_class_name.as_deref(), Some("cephfs-shallow"));
    assert_eq!(
        spec.access_modes.as_deref(),
        Some(["ReadOnlyMany".to_string()].as_slice())
    );
    // volumeMode has no override — always copied from the source.
    assert_eq!(spec.volume_mode.as_deref(), Some("Filesystem"));
    // `staged_class_of` (the status.staged.storageClassName source) sees the override.
    assert_eq!(staged_class_of(&staged).as_deref(), Some("cephfs-shallow"));
}

#[test]
fn staged_pvc_overrides_are_independent_and_empty_modes_inherit() {
    use kopiur_api::common::PvcAccessMode;
    let owner = k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference::default();
    let source = override_test_source();

    // Class-only override: modes still inherited.
    let staging = StagingSpec {
        storage_class_name: Some("cephfs-shallow".into()),
        ..Default::default()
    };
    let ds = data_source_for(CopyMethod::Clone, "src", "vs");
    let staged = build_staged_pvc(
        "db-src",
        "ns",
        &source,
        ds,
        None,
        Some(&staging),
        owner.clone(),
    );
    let spec = staged.spec.as_ref().unwrap();
    assert_eq!(spec.storage_class_name.as_deref(), Some("cephfs-shallow"));
    assert_eq!(
        spec.access_modes.as_deref(),
        Some(["ReadWriteOnce".to_string()].as_slice()),
        "unset accessModes must inherit the source's"
    );

    // Modes-only override: class still inherited. An empty modes vec = no override.
    let staging = StagingSpec {
        access_modes: vec![PvcAccessMode::ReadOnlyMany],
        ..Default::default()
    };
    let ds = data_source_for(CopyMethod::Clone, "src", "vs");
    let staged = build_staged_pvc("db-src", "ns", &source, ds, None, Some(&staging), owner);
    let spec = staged.spec.as_ref().unwrap();
    assert_eq!(
        spec.storage_class_name.as_deref(),
        Some("fast"),
        "unset storageClassName must inherit the source's"
    );
    assert_eq!(
        spec.access_modes.as_deref(),
        Some(["ReadOnlyMany".to_string()].as_slice())
    );
}
