use super::*;

// --- #582: SnapshotDeleteBatch Jobs honor the repository's cache ---------

const CLAIM: &str = "kopiur-cache-snapdel-garage-1a2b3c4d";

fn conc(n: usize) -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::new(n).unwrap()
}

#[test]
fn snapdel_cache_is_emptydir_without_config_or_capacity() {
    for n in [1, 4] {
        assert_eq!(
            snapdel_cache_plan(None, conc(n), CLAIM),
            SnapdelCachePlan::Volume(CacheVolume::EmptyDir)
        );
        for mode in [
            None,
            Some(CacheVolumeMode::Ephemeral),
            Some(CacheVolumeMode::Persistent),
        ] {
            assert_eq!(
                snapdel_cache_plan(Some(&cache(mode, None)), conc(n), CLAIM),
                SnapdelCachePlan::Volume(CacheVolume::EmptyDir),
                "mode {mode:?} without capacity, concurrency {n}"
            );
        }
    }
}

#[test]
fn snapdel_cache_ephemeral_is_sized_ephemeral_at_any_concurrency() {
    for n in [1, 2, 8] {
        for mode in [None, Some(CacheVolumeMode::Ephemeral)] {
            assert_eq!(
                snapdel_cache_plan(Some(&cache(mode, Some("10Gi"))), conc(n), CLAIM),
                SnapdelCachePlan::Volume(CacheVolume::Ephemeral {
                    capacity: "10Gi".into(),
                    storage_class: Some("local-hostpath".into()),
                })
            );
        }
    }
}

#[test]
fn snapdel_cache_persistent_single_flight_gets_the_dedicated_pvc() {
    // The #582 reporter's shape: Persistent, 10Gi, local-hostpath, default
    // maxConcurrentDeleteJobs (1).
    let plan = snapdel_cache_plan(
        Some(&cache(Some(CacheVolumeMode::Persistent), Some("10Gi"))),
        kopiur_api::consts::DEFAULT_MAX_CONCURRENT_DELETE_JOBS,
        CLAIM,
    );
    assert_eq!(
        plan,
        SnapdelCachePlan::Persistent {
            claim_name: CLAIM.into(),
            capacity: "10Gi".into(),
            storage_class: Some("local-hostpath".into()),
        }
    );
    assert_eq!(
        plan.volume(),
        CacheVolume::Pvc {
            claim_name: CLAIM.into()
        }
    );
}

#[test]
fn snapdel_cache_persistent_with_parallel_deletes_is_coerced_to_ephemeral() {
    // Two delete Jobs may run at once; they must never share a RWO claim.
    for n in [2, 3, 16] {
        assert_eq!(
            snapdel_cache_plan(
                Some(&cache(Some(CacheVolumeMode::Persistent), Some("10Gi"))),
                conc(n),
                CLAIM,
            ),
            SnapdelCachePlan::Volume(CacheVolume::Ephemeral {
                capacity: "10Gi".into(),
                storage_class: Some("local-hostpath".into()),
            }),
            "concurrency {n}"
        );
    }
}

#[test]
fn snapdel_cache_plan_volume_passes_per_run_volumes_through() {
    let v = CacheVolume::Ephemeral {
        capacity: "1Gi".into(),
        storage_class: None,
    };
    assert_eq!(SnapdelCachePlan::Volume(v.clone()).volume(), v);
}
