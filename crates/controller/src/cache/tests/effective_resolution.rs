use super::*;

fn repo_with(cache: Option<CacheDefaults>) -> ResolvedRepository {
    ResolvedRepository {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        mover_defaults: cache.map(|c| kopiur_api::common::MoverDefaults {
            cache: Some(c),
            ..Default::default()
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "creds".into(),
                namespace: None,
                key: None,
            },
        }),
        kind: kopiur_api::common::RepositoryKind::Repository,
        repo_namespace: Some("ns".into()),
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        credential_projection_allowed: false,
        owner_ref: Default::default(),
        deletion_protection: None,
        concurrency: None,
        execution: kopiur_api::ExecutionMode::InNamespace,
        mass_deletion_ack: None,
        catalog: None,
        ca_bundle_pem: None,
        unique_id: None,
        refused: None,
    }
}

#[test]
fn effective_cache_overlays_mover_over_repo_defaults() {
    let repo = repo_with(Some(CacheDefaults {
        metadata_cache_size_mb: Some(1024),
        content_cache_size_mb: Some(4096),
        ..Default::default()
    }));
    // No mover override → repo defaults flow through as the connect budgets.
    let eff = effective_cache(&repo, None);
    let tuning = cache_tuning(eff.as_ref(), None).unwrap();
    assert_eq!(tuning.metadata_cache_size_mb, Some(1024));
    assert_eq!(tuning.content_cache_size_mb, Some(4096));

    // Mover overrides content only → metadata still inherited from the repo.
    let mover = CacheDefaults {
        content_cache_size_mb: Some(16384),
        ..Default::default()
    };
    let eff = effective_cache(&repo, Some(&mover));
    let tuning = cache_tuning(eff.as_ref(), None).unwrap();
    assert_eq!(tuning.content_cache_size_mb, Some(16384));
    assert_eq!(tuning.metadata_cache_size_mb, Some(1024));
}

#[test]
fn no_cache_anywhere_is_kopia_defaults() {
    let repo = repo_with(None);
    assert!(
        cache_tuning(effective_cache(&repo, None).as_ref(), None)
            .unwrap()
            .is_unset()
    );
}

fn repo_with_scratch(scratch: Option<ScratchDefaults>) -> ResolvedRepository {
    let mut repo = repo_with(None);
    repo.mover_defaults = scratch.map(|s| kopiur_api::common::MoverDefaults {
        scratch: Some(s),
        ..Default::default()
    });
    repo
}

fn deep(storage_class: Option<&str>, capacity: Option<&str>) -> DeepVerification {
    DeepVerification {
        schedule: kopiur_api::common::CronSpec {
            cron: "0 5 * * 0".into(),
            jitter: None,
            timezone: None,
        },
        storage_class_name: storage_class.map(str::to_string),
        capacity: capacity.map(str::to_string),
        parallel: None,
    }
}

#[test]
fn effective_scratch_overlays_recipe_over_repo_defaults() {
    let repo = repo_with_scratch(Some(ScratchDefaults {
        storage_class_name: Some("fast-ssd".into()),
        capacity: Some("100Gi".into()),
    }));

    // Bare verification.deep → repo defaults flow through.
    let eff = effective_scratch(&repo, &deep(None, None)).unwrap();
    assert_eq!(eff.storage_class_name.as_deref(), Some("fast-ssd"));
    assert_eq!(eff.capacity.as_deref(), Some("100Gi"));

    // Recipe overrides capacity only → storageClass still inherited.
    let eff = effective_scratch(&repo, &deep(None, Some("200Gi"))).unwrap();
    assert_eq!(eff.storage_class_name.as_deref(), Some("fast-ssd")); // repo
    assert_eq!(eff.capacity.as_deref(), Some("200Gi")); // recipe

    // Recipe overrides storageClass only → capacity still inherited.
    let eff = effective_scratch(&repo, &deep(Some("slow-hdd"), None)).unwrap();
    assert_eq!(eff.storage_class_name.as_deref(), Some("slow-hdd")); // recipe
    assert_eq!(eff.capacity.as_deref(), Some("100Gi")); // repo
}

#[test]
fn effective_scratch_is_none_when_nothing_set() {
    let repo = repo_with_scratch(None);
    assert_eq!(effective_scratch(&repo, &deep(None, None)), None);
}

#[test]
fn verify_cache_volume_is_emptydir_without_capacity() {
    // No effective cache, or budgets-only (no capacity) → emptyDir.
    assert_eq!(verify_cache_volume(None), CacheVolume::EmptyDir);
    assert_eq!(
        verify_cache_volume(Some(&CacheDefaults {
            metadata_cache_size_mb: Some(512),
            ..Default::default()
        })),
        CacheVolume::EmptyDir
    );
}

#[test]
fn verify_cache_volume_is_sized_ephemeral_with_capacity() {
    assert_eq!(
        verify_cache_volume(Some(&CacheDefaults {
            capacity: Some("8Gi".into()),
            storage_class_name: Some("fast-ssd".into()),
            ..Default::default()
        })),
        CacheVolume::Ephemeral {
            capacity: "8Gi".into(),
            storage_class: Some("fast-ssd".into()),
        }
    );
}

#[test]
fn verify_cache_volume_coerces_persistent_to_ephemeral() {
    // Verify must NEVER attach the backup's warm persistent PVC (RWO multi-attach):
    // a Persistent cache is coerced to a fresh per-run sized ephemeral volume.
    assert_eq!(
        verify_cache_volume(Some(&CacheDefaults {
            capacity: Some("16Gi".into()),
            storage_class_name: Some("block".into()),
            mode: Some(CacheVolumeMode::Persistent),
            ..Default::default()
        })),
        CacheVolume::Ephemeral {
            capacity: "16Gi".into(),
            storage_class: Some("block".into()),
        }
    );
}
