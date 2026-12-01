use super::*;

// --- cache-defaults merge (repository cacheDefaults ← mover.cache) ---

#[test]
fn cache_defaults_merge_overlays_field_by_field() {
    // Neither side → nothing to apply.
    assert_eq!(CacheDefaults::merge(None, None), None);

    let repo = CacheDefaults {
        capacity: Some("8Gi".into()),
        storage_class_name: Some("standard".into()),
        metadata_cache_size_mb: Some(1024),
        content_cache_size_mb: Some(4096),
        mode: Some(CacheVolumeMode::Ephemeral),
        ..Default::default()
    };
    // Only base → base verbatim.
    assert_eq!(CacheDefaults::merge(Some(&repo), None), Some(repo.clone()));

    // Override wins per-field; unset override fields fall back to base.
    let mover = CacheDefaults {
        capacity: Some("32Gi".into()),
        storage_class_name: None,
        metadata_cache_size_mb: None,
        content_cache_size_mb: Some(16384),
        mode: Some(CacheVolumeMode::Persistent),
        ..Default::default()
    };
    let merged = CacheDefaults::merge(Some(&repo), Some(&mover)).unwrap();
    assert_eq!(merged.capacity.as_deref(), Some("32Gi")); // override
    assert_eq!(merged.storage_class_name.as_deref(), Some("standard")); // base
    assert_eq!(merged.metadata_cache_size_mb, Some(1024)); // base
    assert_eq!(merged.content_cache_size_mb, Some(16384)); // override
    assert_eq!(merged.mode, Some(CacheVolumeMode::Persistent)); // override
    assert_eq!(merged.effective_mode(), CacheVolumeMode::Persistent);

    // Unset mode defaults to Ephemeral.
    assert_eq!(
        CacheDefaults::default().effective_mode(),
        CacheVolumeMode::Ephemeral
    );
}

#[test]
fn scratch_defaults_merge_overlays_field_by_field() {
    // Neither side → nothing to apply.
    assert_eq!(ScratchDefaults::merge(None, None), None);

    let repo = ScratchDefaults {
        storage_class_name: Some("fast-ssd".into()),
        capacity: Some("100Gi".into()),
    };
    // Only base → base verbatim.
    assert_eq!(
        ScratchDefaults::merge(Some(&repo), None),
        Some(repo.clone())
    );
    // Only override → override verbatim.
    let over_only = ScratchDefaults {
        storage_class_name: Some("slow-hdd".into()),
        capacity: None,
    };
    assert_eq!(
        ScratchDefaults::merge(None, Some(&over_only)),
        Some(over_only.clone())
    );

    // Override wins per-field; unset override fields fall back to base.
    let recipe = ScratchDefaults {
        storage_class_name: None,
        capacity: Some("200Gi".into()),
    };
    let merged = ScratchDefaults::merge(Some(&repo), Some(&recipe)).unwrap();
    assert_eq!(merged.storage_class_name.as_deref(), Some("fast-ssd")); // base
    assert_eq!(merged.capacity.as_deref(), Some("200Gi")); // override

    // Mixed the other way: storageClass from the recipe, capacity from the repo.
    let recipe2 = ScratchDefaults {
        storage_class_name: Some("fast-ssd".into()),
        capacity: None,
    };
    let merged2 = ScratchDefaults::merge(Some(&repo), Some(&recipe2)).unwrap();
    assert_eq!(merged2.storage_class_name.as_deref(), Some("fast-ssd"));
    assert_eq!(merged2.capacity.as_deref(), Some("100Gi")); // base
}

#[test]
fn mover_defaults_scratch_round_trips() {
    let yaml = r#"
scratch:
  storageClassName: fast-ssd
  capacity: 100Gi
"#;
    let md: MoverDefaults = crate::testutil::from_yaml(yaml);
    let scratch = md.scratch.expect("scratch present");
    assert_eq!(scratch.storage_class_name.as_deref(), Some("fast-ssd"));
    assert_eq!(scratch.capacity.as_deref(), Some("100Gi"));
}
