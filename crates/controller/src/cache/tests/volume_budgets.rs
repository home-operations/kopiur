use super::*;

// --- #613: budgets against the mounted volume; resize Events ---------------

#[test]
fn cache_tuning_defaults_against_the_volume_capacity() {
    let eff = CacheDefaults {
        capacity: Some("10Gi".into()),
        ..Default::default()
    };
    // The capacity handed in (the volume actually mounted) wins over the config's.
    let t = cache_tuning(Some(&eff), Some("4Gi")).unwrap();
    assert_eq!(t.content_cache_size_mb, Some(2457));
    assert_eq!(t.metadata_cache_size_mb, Some(614));
    // An emptyDir has no capacity: nothing to default against.
    assert!(cache_tuning(Some(&eff), None).unwrap().is_unset());
}

#[test]
fn cache_budgets_error_is_a_validation_error_naming_the_fix() {
    let eff = CacheDefaults {
        content_cache_size: Some(kopiur_api::common::CacheSize::Percent(40)),
        ..Default::default()
    };
    let err = cache_budgets(Some(&eff), None).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, crate::error::Error::Validation(_)), "{msg}");
    assert!(msg.contains("Fix:"), "{msg}");
}

#[test]
fn configured_capacity_only_for_sized_per_run_volumes() {
    assert_eq!(configured_capacity(&CacheVolume::EmptyDir), None);
    assert_eq!(
        configured_capacity(&CacheVolume::Ephemeral {
            capacity: "8Gi".into(),
            storage_class: None
        }),
        Some("8Gi")
    );
    assert_eq!(
        configured_capacity(&CacheVolume::Pvc {
            claim_name: "c".into()
        }),
        None
    );
}

#[test]
fn resize_events_say_what_why_and_fix_within_the_note_limit() {
    use crate::io::CachePvcResize;
    let claim = "kopiur-cache-some-very-long-policy-name-ns-abcdef";
    let recreate = CachePvcOwner::Reference(Default::default()).recreate_hint();
    assert_eq!(
        cache_pvc_resize_event(claim, &CachePvcResize::Unchanged, &recreate),
        None
    );

    let grown = cache_pvc_resize_event(
        claim,
        &CachePvcResize::Expanded {
            from: "1Gi".into(),
            to: "2Gi".into(),
        },
        &recreate,
    )
    .unwrap();
    assert_eq!(grown.severity, ResizeEventSeverity::Normal);
    assert_eq!(grown.reason, "CachePvcExpanded");

    let refused = cache_pvc_resize_event(
        claim,
        &CachePvcResize::ExpansionNotAllowed {
            current: "1Gi".into(),
            requested: "2Gi".into(),
            reason: "its StorageClass `standard` does not set `allowVolumeExpansion: true`".into(),
        },
        &recreate,
    )
    .unwrap();
    let shrink = cache_pvc_resize_event(
        claim,
        &CachePvcResize::ShrinkRefused {
            current: "4Gi".into(),
            requested: "2Gi".into(),
        },
        &recreate,
    )
    .unwrap();
    for (ev, reason) in [
        (&refused, "CachePvcExpansionNotAllowed"),
        (&shrink, "CachePvcShrinkRefused"),
    ] {
        assert_eq!(ev.severity, ResizeEventSeverity::Warning);
        assert_eq!(ev.reason, reason);
        assert!(ev.note.contains(claim), "names the PVC: {}", ev.note);
        assert!(ev.note.contains("Fix:"), "carries the fix: {}", ev.note);
        assert!(ev.note.len() <= 1024, "Event note limit: {}", ev.note.len());
    }
    assert!(refused.note.contains("allowVolumeExpansion"));
    assert!(shrink.note.contains("cannot shrink"));
    // The in-namespace wording is unchanged: its author can delete the PVC.
    assert!(
        shrink
            .note
            .contains("Fix: delete the PVC so the next run recreates it at 2Gi"),
        "{}",
        shrink.note
    );
}

/// A central claim is in the operator namespace, where the owner's author
/// has no rights. "Delete the PVC" is not a fix that author can apply, so
/// the Event names one that is, and still fits an Event note.
#[test]
fn a_central_claims_resize_events_name_a_fix_the_owner_can_apply() {
    use crate::io::CachePvcResize;
    let policy = CachePvcOwner::Central {
        kind: crate::io::CentralCacheOwnerKind::SnapshotPolicy {
            repository: "shared".into(),
            source_pvc: None,
        },
        namespace: "billing".into(),
        name: "pg".into(),
        uid: "uid-pg".into(),
    };
    let restore = CachePvcOwner::Central {
        kind: crate::io::CentralCacheOwnerKind::Restore,
        namespace: "billing".into(),
        name: "pg-restore".into(),
        uid: "uid-restore".into(),
    };
    let claim = "kopiur-system/kopiur-cache-some-very-long-policy-name-94c57734fbfe76da";
    let refusals = |owner: &CachePvcOwner| {
        [
            CachePvcResize::ExpansionNotAllowed {
                current: "1Gi".into(),
                requested: "2Gi".into(),
                reason: "its StorageClass `standard` does not set `allowVolumeExpansion: true`"
                    .into(),
            },
            CachePvcResize::ShrinkRefused {
                current: "4Gi".into(),
                requested: "2Gi".into(),
            },
        ]
        .map(|r| cache_pvc_resize_event(claim, &r, &owner.recreate_hint()).unwrap())
    };
    for ev in refusals(&policy) {
        assert!(
            ev.note
                .contains(kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION),
            "names the reset annotation: {}",
            ev.note
        );
        assert!(!ev.note.contains("delete the PVC"), "{}", ev.note);
        assert!(ev.note.len() <= 1024, "Event note limit: {}", ev.note.len());
    }
    for ev in refusals(&restore) {
        assert!(ev.note.contains("administrator"), "{}", ev.note);
        assert!(ev.note.len() <= 1024, "Event note limit: {}", ev.note.len());
    }
}

#[test]
fn only_a_persistent_claim_is_recorded_in_status() {
    assert_eq!(
        mounted_claim(
            &CacheVolume::Pvc {
                claim_name: "kopiur-cache-pg".into()
            },
            "kopiur-system"
        ),
        Some(kopiur_api::common::CacheClaimRef {
            namespace: "kopiur-system".into(),
            name: "kopiur-cache-pg".into(),
        })
    );
    assert_eq!(mounted_claim(&CacheVolume::EmptyDir, "ns"), None);
    assert_eq!(
        mounted_claim(
            &CacheVolume::Ephemeral {
                capacity: "1Gi".into(),
                storage_class: None
            },
            "ns"
        ),
        None
    );
}

// --- #707 review follow-ups --------------------------------------------------

/// Greptile on #707: a Persistent cache grown 1Gi→2Gi with
/// `contentCacheSize: { size: 1Gi }` passes admission, but while the claim still
/// reports 1Gi (the filesystem only finishes growing when a pod mounts it —
/// `FileSystemResizePending`) resolving against 1Gi failed, BEFORE the mover Job
/// that would finish the resize was created. Every retry hit the same check.
/// Budgets now resolve against the configured capacity and shrink to fit.
#[test]
fn a_pending_resize_never_blocks_the_run_budgets_shrink_to_fit() {
    let eff = CacheDefaults {
        capacity: Some("2Gi".into()),
        mode: Some(CacheVolumeMode::Persistent),
        content_cache_size: Some(kopiur_api::common::CacheSize::Size("1Gi".into())),
        ..Default::default()
    };
    // What the old code did: resolve against the claim's current size.
    assert!(cache_budgets(Some(&eff), Some("1Gi")).is_err());
    let volume = ResolvedCacheVolume {
        volume: CacheVolume::Pvc {
            claim_name: "c".into(),
        },
        capacity: Some("1Gi".into()),
        configured: Some("2Gi".into()),
    };
    let r = cache_budgets_for_volume(Some(&eff), &volume).expect("the run must proceed");
    assert_eq!(r.content_cache_size_mb, Some(512));
    assert_eq!(r.metadata_cache_size_mb, Some(153));
    assert_eq!(r.capacity.as_deref(), Some("1Gi"));
    // Once the claim catches up, the full budgets apply.
    let caught_up = ResolvedCacheVolume {
        capacity: Some("2Gi".into()),
        ..volume
    };
    let r = cache_budgets_for_volume(Some(&eff), &caught_up).unwrap();
    assert_eq!(r.content_cache_size_mb, Some(1024));
}

/// Greptile on #707: both replication kinds accepted `mover.cache` but their Jobs
/// used an unsized emptyDir and kopia's default budgets. A RepositoryReplication
/// now gets the resolved per-run cache volume (Persistent coerced to a fresh
/// ephemeral volume, as for verification — a replication run must not share a
/// ReadWriteOnce claim) and budgets sized to it.
#[test]
fn repository_replication_gets_the_resolved_cache() {
    let eff = CacheDefaults {
        capacity: Some("2Gi".into()),
        storage_class_name: Some("fast".into()),
        mode: Some(CacheVolumeMode::Persistent),
        ..Default::default()
    };
    let (volume, tuning) = replication_cache(Some(&eff), std::num::NonZeroU32::MIN).unwrap();
    assert_eq!(
        volume,
        CacheVolume::Ephemeral {
            capacity: "2Gi".into(),
            storage_class: Some("fast".into()),
        }
    );
    assert_eq!(tuning.content_cache_size_mb, Some(1228));
    assert_eq!(tuning.metadata_cache_size_mb, Some(307));
    // No cache config → emptyDir + kopia defaults, exactly as before.
    let (volume, tuning) = replication_cache(None, std::num::NonZeroU32::MIN).unwrap();
    assert_eq!(volume, CacheVolume::EmptyDir);
    assert!(tuning.is_unset());
}

/// A SnapshotReplication connects BOTH repositories, each with its own kopia
/// cache on the one cache volume, so each gets half: the two together still fit.
#[test]
fn snapshot_replication_splits_the_volume_between_its_two_caches() {
    let eff = CacheDefaults {
        capacity: Some("2Gi".into()),
        ..Default::default()
    };
    let (_, tuning) = replication_cache(Some(&eff), std::num::NonZeroU32::new(2).unwrap()).unwrap();
    assert_eq!(tuning.content_cache_size_mb, Some(614));
    assert_eq!(tuning.metadata_cache_size_mb, Some(153));
    let both = 2 * (614 + 153);
    assert!(
        both * 100 <= 2048 * 90,
        "two caches must fit the volume: {both}"
    );
}

/// Greptile on #714: with `capacity: 3Mi` a SnapshotReplication split the
/// volume into 1MiB shares, but each of its two caches kept 1MiB + 1MiB — 4MiB
/// of budgets on a 3MiB volume. Every cache on a shared volume now fits.
///
/// A follow-up review pointed out that refusing such a run would stop a STORED
/// replication (admission only refuses new or edited blocks), so instead the
/// per-run volume is raised to the minimum that holds every cache (6Mi for two).
#[test]
fn shared_cache_volumes_fit_every_cache_and_tiny_ones_are_raised() {
    let two = std::num::NonZeroU32::new(2).unwrap();
    for small in ["3Mi", "5Mi"] {
        let tiny = CacheDefaults {
            capacity: Some(small.into()),
            storage_class_name: Some("fast".into()),
            ..Default::default()
        };
        let (volume, t) = replication_cache(Some(&tiny), two)
            .expect("a stored replication with a tiny cache must still run");
        assert_eq!(
            volume,
            CacheVolume::Ephemeral {
                capacity: "6Mi".into(),
                storage_class: Some("fast".into()),
            },
            "{small}: the per-run volume is raised to the two-cache minimum"
        );
        let all = 2 * (t.content_cache_size_mb.unwrap() + t.metadata_cache_size_mb.unwrap());
        assert!(
            all * 100 <= 6 * 90,
            "{small}: two caches total {all}MiB on 6Mi"
        );
    }
    for cap in [6, 7, 10, 33, 100, 1000] {
        let eff = CacheDefaults {
            capacity: Some(format!("{cap}Mi")),
            ..Default::default()
        };
        let (_, t) = replication_cache(Some(&eff), two).unwrap();
        let all = 2 * (t.content_cache_size_mb.unwrap() + t.metadata_cache_size_mb.unwrap());
        assert!(all * 100 <= cap * 90, "{cap}Mi: two caches total {all}MiB");
    }
}
