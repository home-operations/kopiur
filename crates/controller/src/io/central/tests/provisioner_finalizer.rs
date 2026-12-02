use super::*;

fn finalizers(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// kubernetes-csi/external-provisioner#1613: the provisioner's finalizer is
/// left on the VolumeSnapshot after a cross-namespace restore. It is removed
/// only when Kopiur asked for the deletion, saw the restore finish, and
/// nothing else is still restoring.
#[test]
fn the_stale_provisioner_finalizer_is_released_only_with_proof_the_restore_finished() {
    use SourceProtection::{NotHeld, Release, Unproven, Wait};
    let held = finalizers(&[
        "snapshot.storage.kubernetes.io/volumesnapshot-bound-protection",
        PROVISIONER_SOURCE_PROTECTION_FINALIZER,
    ]);
    assert_eq!(
        source_protection_decision(&held, true, true, false),
        Release
    );
    // Another claim is still being provisioned from it.
    assert_eq!(source_protection_decision(&held, true, true, true), Wait);
    // The run was aborted while its claim was provisioning. The claim being
    // gone proves nothing: the provisioner still creates a deleted claim's
    // volume, and that reads the snapshot. Never release on absence alone.
    assert_eq!(
        source_protection_decision(&held, true, false, false),
        Unproven
    );
    assert_eq!(
        source_protection_decision(&held, true, false, true),
        Unproven
    );
    // Not being deleted: never strip a finalizer from a live snapshot.
    assert_eq!(
        source_protection_decision(&held, false, true, false),
        NotHeld
    );
    // Held by someone else's finalizer only: not Kopiur's to release.
    let others =
        finalizers(&["snapshot.storage.kubernetes.io/volumesnapshot-as-source-protection"]);
    assert_eq!(
        source_protection_decision(&others, true, true, false),
        NotHeld
    );
    assert_eq!(source_protection_decision(&[], true, true, false), NotHeld);
}

#[test]
fn a_restore_counts_as_finished_only_for_a_bound_claim_of_that_snapshot() {
    let pvc = |phase: Option<&str>, volume: Option<&str>| -> PersistentVolumeClaim {
        serde_json::from_value(serde_json::json!({
            "metadata": { "name": "c", "namespace": "kopiur-system" },
            "spec": {
                "volumeName": volume,
                "dataSourceRef": {
                    "apiGroup": SNAPSHOT_GROUP, "kind": "VolumeSnapshot",
                    "name": "snap", "namespace": "billing",
                },
            },
            "status": { "phase": phase },
        }))
        .unwrap()
    };
    let finished = |pvc: &PersistentVolumeClaim| stage_restore_finished(pvc, "billing", "snap");
    assert!(finished(&pvc(Some("Bound"), Some("pvc-1"))));
    // Still provisioning, in every spelling of it.
    assert!(!finished(&pvc(Some("Pending"), None)));
    assert!(!finished(&pvc(None, None)));
    assert!(!finished(&pvc(Some("Pending"), Some("pvc-1"))));
    assert!(!finished(&pvc(Some("Bound"), None)));
    assert!(!finished(&pvc(Some("Bound"), Some(""))));
    assert!(!finished(&pvc(Some("Lost"), Some("pvc-1"))));
    assert!(!finished(&PersistentVolumeClaim::default()));

    // Bound, but not from this snapshot: the feature gate was off and the
    // API server dropped the reference, so the claim is an empty volume.
    let mut unreferenced = pvc(Some("Bound"), Some("pvc-1"));
    unreferenced.spec.as_mut().unwrap().data_source_ref = None;
    assert!(!finished(&unreferenced));
    let bound = pvc(Some("Bound"), Some("pvc-1"));
    assert!(!stage_restore_finished(&bound, "billing", "other"));
    assert!(!stage_restore_finished(&bound, "payments", "snap"));
}

/// The external-provisioner's own "still in use" test: a claim that names
/// the snapshot and has not bound.
#[test]
fn only_an_unbound_claim_of_that_snapshot_holds_it() {
    let cross = |phase| {
        claim(
            "kopiur-system",
            phase,
            None,
            Some(("snap", Some("billing"))),
        )
    };
    assert!(claim_pending_from_snapshot(
        &cross(Some("Pending")),
        "billing",
        "snap"
    ));
    // No status yet is as unbound as `Pending`.
    assert!(claim_pending_from_snapshot(&cross(None), "billing", "snap"));
    assert!(claim_pending_from_snapshot(
        &cross(Some("")),
        "billing",
        "snap"
    ));
    // Provisioning finished: the snapshot is no longer needed.
    assert!(!claim_pending_from_snapshot(
        &cross(Some("Bound")),
        "billing",
        "snap"
    ));
    assert!(!claim_pending_from_snapshot(
        &cross(Some("Lost")),
        "billing",
        "snap"
    ));

    // A namespace-local `dataSource`, and a `dataSourceRef` without a namespace.
    let local = claim("billing", Some("Pending"), Some("snap"), None);
    assert!(claim_pending_from_snapshot(&local, "billing", "snap"));
    let local_ref = claim("billing", Some("Pending"), None, Some(("snap", None)));
    assert!(claim_pending_from_snapshot(&local_ref, "billing", "snap"));
    let empty_ns = claim("billing", Some("Pending"), None, Some(("snap", Some(""))));
    assert!(claim_pending_from_snapshot(&empty_ns, "billing", "snap"));

    // Another snapshot, or the same name in another namespace.
    assert!(!claim_pending_from_snapshot(&local, "billing", "other"));
    assert!(!claim_pending_from_snapshot(&local, "payments", "snap"));
    let elsewhere = claim(
        "kopiur-system",
        Some("Pending"),
        None,
        Some(("snap", Some("payments"))),
    );
    assert!(!claim_pending_from_snapshot(&elsewhere, "billing", "snap"));

    // Not a snapshot restore at all.
    let plain = claim("billing", Some("Pending"), None, None);
    assert!(!claim_pending_from_snapshot(&plain, "billing", "snap"));
    let clone: PersistentVolumeClaim = serde_json::from_value(serde_json::json!({
        "metadata": { "name": "c", "namespace": "billing" },
        "spec": { "dataSource": { "kind": "PersistentVolumeClaim", "name": "snap" } },
        "status": { "phase": "Pending" },
    }))
    .unwrap();
    assert!(!claim_pending_from_snapshot(&clone, "billing", "snap"));
}

/// The wait on a held snapshot is bounded, so a claim Kopiur does not own
/// cannot keep a terminal Snapshot polling (or its deletion waiting) forever.
#[test]
fn a_held_snapshot_is_polled_for_a_bounded_time() {
    assert!(within_release_window(1_000, 1_000));
    assert!(within_release_window(1_000, 1_059));
    assert!(!within_release_window(1_000, 1_060));
    assert!(!within_release_window(1_000, 5_000));
    // A deletion timestamp ahead of this clock still counts as recent.
    assert!(within_release_window(1_000, 990));
}
