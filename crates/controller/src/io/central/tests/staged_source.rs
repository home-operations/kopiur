use super::*;

fn in_namespace_staged_pvc() -> PersistentVolumeClaim {
    PersistentVolumeClaim {
        metadata: ObjectMeta {
            name: Some("nightly-src".into()),
            namespace: Some("kopiur-system".into()),
            owner_references: Some(vec![owner("uid-1")]),
            labels: Some(child_labels(&[])),
            ..Default::default()
        },
        spec: Some(PersistentVolumeClaimSpec {
            data_source: Some(TypedLocalObjectReference {
                api_group: Some(SNAPSHOT_GROUP.into()),
                kind: "VolumeSnapshot".into(),
                name: "nightly-snap".into(),
            }),
            ..Default::default()
        }),
        status: None,
    }
}

#[test]
fn centralizing_a_staged_pvc_swaps_the_data_source_and_the_ownership() {
    let mut pvc = in_namespace_staged_pvc();
    let snap = CrossNamespaceSource::VolumeSnapshot("nightly-snap");
    centralize_staged_pvc(&mut pvc, "billing", snap, "nightly", "uid-1");

    let spec = pvc.spec.as_ref().unwrap();
    // The API server rejects `dataSource` beside `dataSourceRef.namespace`.
    assert_eq!(spec.data_source, None);
    let r = spec.data_source_ref.as_ref().unwrap();
    assert_eq!(r.api_group.as_deref(), Some(SNAPSHOT_GROUP));
    assert_eq!(r.kind, "VolumeSnapshot");
    assert_eq!(r.name, "nightly-snap");
    assert_eq!(r.namespace.as_deref(), Some("billing"));

    // A cross-namespace owner reference gets the object garbage collected.
    assert_eq!(pvc.metadata.owner_references, None);
    assert!(is_ours(&pvc.metadata, "uid-1"));
    assert!(!is_ours(&pvc.metadata, "uid-2"));
    assert_eq!(
        pvc.metadata.annotations.as_ref().unwrap()[CENTRAL_SNAPSHOT_ANNOTATION],
        "billing/nightly"
    );
    // The managed-by label the builder set survives.
    assert!(
        pvc.metadata
            .labels
            .as_ref()
            .unwrap()
            .contains_key(crate::consts::MANAGED_BY_LABEL)
    );
    assert!(cross_namespace_ref_survived(&pvc, "billing", snap));
}

/// `copyMethod: Clone` names the source PVC itself. The core group is an
/// ABSENT `apiGroup` on the claim and an empty `group` on the grant: that
/// pair is what the CSI provisioner's grant check matches.
#[test]
fn a_clone_stage_references_the_source_pvc_across_namespaces() {
    let clone = CrossNamespaceSource::Pvc("data");
    let mut pvc = in_namespace_staged_pvc();
    centralize_staged_pvc(&mut pvc, "billing", clone, "nightly", "uid-1");
    let spec = pvc.spec.as_ref().unwrap();
    assert_eq!(spec.data_source, None);
    let r = spec.data_source_ref.as_ref().unwrap();
    assert_eq!(r.api_group, None);
    assert_eq!(r.kind, "PersistentVolumeClaim");
    assert_eq!(r.name, "data");
    assert_eq!(r.namespace.as_deref(), Some("billing"));
    assert!(cross_namespace_ref_survived(&pvc, "billing", clone));
    // A snapshot of the same name is a different object.
    assert!(!cross_namespace_ref_survived(
        &pvc,
        "billing",
        CrossNamespaceSource::VolumeSnapshot("data")
    ));

    let grant = build_reference_grant(
        "nightly-grant",
        "billing",
        "kopiur-system",
        clone,
        owner("uid-1"),
    );
    assert_eq!(
        grant.data["spec"]["to"],
        serde_json::json!([{
            "group": "",
            "kind": "PersistentVolumeClaim",
            "name": "data",
        }])
    );
}

/// A group member restores from a member snapshot, whose name only its
/// staged claim records. Cleanup reads it from there.
#[test]
fn the_snapshot_a_central_stage_restores_from_is_read_off_the_claim() {
    let mut from_snapshot = in_namespace_staged_pvc();
    centralize_staged_pvc(
        &mut from_snapshot,
        "billing",
        CrossNamespaceSource::VolumeSnapshot("snapshot-4f2a"),
        "nightly",
        "uid-1",
    );
    assert_eq!(
        staged_from_snapshot(&from_snapshot, "billing").as_deref(),
        Some("snapshot-4f2a")
    );
    // Another namespace's snapshot of that name is not it.
    assert_eq!(staged_from_snapshot(&from_snapshot, "payments"), None);

    // A clone names a PVC: there is no snapshot to mark or release.
    let mut clone = in_namespace_staged_pvc();
    centralize_staged_pvc(
        &mut clone,
        "billing",
        CrossNamespaceSource::Pvc("data"),
        "nightly",
        "uid-1",
    );
    assert_eq!(staged_from_snapshot(&clone, "billing"), None);
    assert_eq!(
        staged_from_snapshot(&PersistentVolumeClaim::default(), "billing"),
        None
    );
}

/// The data-loss guard: with the feature gate off, kube-apiserver stores the
/// claim WITHOUT its `dataSourceRef`, i.e. as a request for an empty volume.
#[test]
fn a_stored_claim_without_the_cross_namespace_ref_is_detected() {
    let snap = CrossNamespaceSource::VolumeSnapshot("nightly-snap");
    let mut pvc = in_namespace_staged_pvc();
    centralize_staged_pvc(&mut pvc, "billing", snap, "nightly", "uid-1");

    let mut dropped = pvc.clone();
    dropped.spec.as_mut().unwrap().data_source_ref = None;
    assert!(!cross_namespace_ref_survived(&dropped, "billing", snap));

    // Namespace stripped: it would resolve to a snapshot in the operator namespace.
    let mut local = pvc.clone();
    local
        .spec
        .as_mut()
        .unwrap()
        .data_source_ref
        .as_mut()
        .unwrap()
        .namespace = None;
    assert!(!cross_namespace_ref_survived(&local, "billing", snap));

    assert!(!cross_namespace_ref_survived(&pvc, "payments", snap));
    assert!(!cross_namespace_ref_survived(
        &pvc,
        "billing",
        CrossNamespaceSource::VolumeSnapshot("other-snap")
    ));
    let no_spec = PersistentVolumeClaim::default();
    assert!(!cross_namespace_ref_survived(&no_spec, "billing", snap));

    let message = cross_namespace_disabled_message("kopiur-system", "nightly-abc-src");
    assert!(
        message.contains("CrossNamespaceVolumeDataSource=true"),
        "{message}"
    );
    assert!(message.contains("no backup was taken"), "{message}");
}

#[test]
fn the_reference_grant_names_one_snapshot_and_one_consumer_namespace() {
    let grant = build_reference_grant(
        "nightly-grant",
        "billing",
        "kopiur-system",
        CrossNamespaceSource::VolumeSnapshot("nightly-snap"),
        owner("uid-1"),
    );
    assert_eq!(grant.metadata.namespace.as_deref(), Some("billing"));
    assert_eq!(
        grant.types.as_ref().unwrap().api_version,
        "gateway.networking.k8s.io/v1beta1"
    );
    assert_eq!(
        grant.data["spec"],
        serde_json::json!({
            "from": [{
                "group": "",
                "kind": "PersistentVolumeClaim",
                "namespace": "kopiur-system",
            }],
            // `name` narrows the grant to this run's snapshot; without it
            // every VolumeSnapshot in the namespace would be restorable.
            "to": [{
                "group": "snapshot.storage.k8s.io",
                "kind": "VolumeSnapshot",
                "name": "nightly-snap",
            }],
        })
    );
    // Same namespace as the Snapshot CR, so the owner reference is valid.
    assert_eq!(grant.metadata.owner_references, Some(vec![owner("uid-1")]));
    assert_eq!(reference_grant_name("nightly"), "nightly-grant");
}

#[test]
fn the_status_binding_lives_with_the_snapshot_and_names_the_central_service_account() {
    let rb = build_central_status_binding(
        "billing",
        "kopiur-central-mover",
        "kopiur-central-mover",
        "kopiur-system",
        "kopiur-central-mover",
    );
    assert_eq!(rb.metadata.namespace.as_deref(), Some("billing"));
    assert_eq!(rb.metadata.name.as_deref(), Some("kopiur-central-mover"));
    assert_eq!(rb.role_ref.kind, "ClusterRole");
    assert_eq!(rb.role_ref.name, "kopiur-central-mover");
    let subject = &rb.subjects.as_ref().unwrap()[0];
    assert_eq!(subject.kind, "ServiceAccount");
    assert_eq!(subject.name, "kopiur-central-mover");
    assert_eq!(subject.namespace.as_deref(), Some("kopiur-system"));
}

#[test]
fn only_a_central_bind_failure_carries_the_provisioner_hint() {
    let central = MoverSite::Central(CentralSite {
        namespace: "kopiur-system".into(),
        job_name: "j".into(),
    });
    let hinted = central.with_bind_hint("did not bind".into());
    assert!(hinted.starts_with("did not bind. "), "{hinted}");
    assert!(hinted.contains("external-provisioner"), "{hinted}");
    assert!(hinted.contains("referencegrants"), "{hinted}");
    assert_eq!(
        MoverSite::InNamespace.with_bind_hint("did not bind".into()),
        "did not bind"
    );
}

#[test]
fn a_central_object_is_foreign_to_every_run_but_its_own() {
    let central = MoverSite::Central(CentralSite {
        namespace: "kopiur-system".into(),
        job_name: "j".into(),
    });
    let mut marked = ObjectMeta::default();
    mark_central(&mut marked, "billing", "nightly", "uid-1");
    let plain = ObjectMeta::default();

    // Its own run.
    assert!(!central.is_foreign(&marked, "uid-1"));
    // Another central run, and an in-namespace run whose Snapshot happens to
    // be named like the central object: neither may touch it.
    assert!(central.is_foreign(&marked, "uid-2"));
    assert!(MoverSite::InNamespace.is_foreign(&marked, "uid-1"));
    // An unlabelled object is an in-namespace run's, never a central run's.
    assert!(!MoverSite::InNamespace.is_foreign(&plain, "uid-1"));
    assert!(central.is_foreign(&plain, "uid-1"));
}

#[test]
fn a_central_run_always_has_a_stage_to_reap() {
    let central = MoverSite::Central(CentralSite {
        namespace: "kopiur-system".into(),
        job_name: "j".into(),
    });
    // The staged PVC exists before `status.staged` is stamped.
    assert!(central.may_have_stage(false));
    assert!(central.may_have_stage(true));
    assert!(!MoverSite::InNamespace.may_have_stage(false));
    assert!(MoverSite::InNamespace.may_have_stage(true));
}
