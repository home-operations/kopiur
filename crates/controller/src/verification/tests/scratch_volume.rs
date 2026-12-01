use super::*;

// --- scratch volume resolution (capacity gates emptyDir vs ephemeral PVC) ---
// The repo↔recipe merge itself is covered in `crate::cache` tests; here we test
// the capacity gate over the already-merged effective `ScratchDefaults`.

fn scratch(capacity: Option<&str>, storage_class: Option<&str>) -> ScratchDefaults {
    ScratchDefaults {
        storage_class_name: storage_class.map(Into::into),
        capacity: capacity.map(Into::into),
    }
}

#[test]
fn scratch_volume_defaults_to_emptydir_when_capacity_unset() {
    // Zero-config: the common "just enable deep verify" case. An emptyDir is
    // writable by the non-root mover (like the kopia cache), fixing the
    // original `mkdir /scratch: permission denied`. Also covers no effective
    // config at all (None).
    assert_eq!(scratch_volume(None), CacheVolume::EmptyDir);
    assert_eq!(
        scratch_volume(Some(&scratch(None, None))),
        CacheVolume::EmptyDir
    );
}

#[test]
fn scratch_volume_storageclass_without_capacity_is_still_emptydir() {
    // Mirrors resolve_cache_volume: capacity is the gate. storageClassName has
    // no effect on an emptyDir, so without capacity we stay emptyDir.
    assert_eq!(
        scratch_volume(Some(&scratch(None, Some("openebs-hostpath")))),
        CacheVolume::EmptyDir
    );
}

#[test]
fn scratch_volume_with_capacity_is_a_sized_ephemeral_volume() {
    assert_eq!(
        scratch_volume(Some(&scratch(Some("50Gi"), Some("fast-ssd")))),
        CacheVolume::Ephemeral {
            capacity: "50Gi".into(),
            storage_class: Some("fast-ssd".into()),
        }
    );
    // capacity alone → cluster default storage class.
    assert_eq!(
        scratch_volume(Some(&scratch(Some("10Gi"), None))),
        CacheVolume::Ephemeral {
            capacity: "10Gi".into(),
            storage_class: None,
        }
    );
}

fn deep_verification(storage_class: Option<&str>, capacity: Option<&str>) -> Verification {
    Verification {
        quick: None,
        deep: Some(DeepVerification {
            schedule: CronSpec {
                cron: "0 5 * * 0".into(),
                jitter: None,
                timezone: None,
            },
            storage_class_name: storage_class.map(Into::into),
            capacity: capacity.map(Into::into),
            parallel: None,
        }),
        success_expr: None,
        verify_files_percent: None,
    }
}

#[test]
fn scratch_storage_class_state_flags_only_storageclass_without_capacity() {
    let repo = sample_repo(); // no moverDefaults.scratch

    // No verification.deep at all → no condition to surface.
    assert!(scratch_storage_class_state(&repo, &verification(Some("0 4 * * *"), None)).is_none());

    // Zero-config deep (emptyDir) → honored (not ignored).
    assert!(
        !scratch_storage_class_state(&repo, &deep_verification(None, None))
            .unwrap()
            .ignored
    );

    // storageClass without capacity → ignored (the no-op the user must fix).
    let st =
        scratch_storage_class_state(&repo, &deep_verification(Some("fast-ssd"), None)).unwrap();
    assert!(st.ignored);
    assert!(st.message.contains("fast-ssd"));
    assert!(st.message.contains("capacity"));

    // storageClass + capacity → honored.
    assert!(
        !scratch_storage_class_state(&repo, &deep_verification(Some("fast-ssd"), Some("50Gi")))
            .unwrap()
            .ignored
    );
}

#[test]
fn scratch_storage_class_state_honors_repo_supplied_capacity() {
    // Repo-level moverDefaults.scratch.capacity makes a policy-only storageClass
    // NOT a no-op — the merged result has a capacity. (Guards the webhook
    // false-positive we deliberately avoid by validating post-merge.)
    let mut repo = sample_repo();
    repo.mover_defaults = Some(kopiur_api::common::MoverDefaults {
        scratch: Some(ScratchDefaults {
            storage_class_name: None,
            capacity: Some("100Gi".into()),
        }),
        ..Default::default()
    });
    let st =
        scratch_storage_class_state(&repo, &deep_verification(Some("fast-ssd"), None)).unwrap();
    assert!(
        !st.ignored,
        "repo-supplied capacity should make the SC honored"
    );
}
