use super::*;

// --- a claim that is being deleted -------------------------------------------

/// A pod cannot start on a claim that is being deleted: it stays `Pending`,
/// and once the claim is gone it waits on a PVC that does not exist. So such a
/// claim is not mounted and not resized. This is what a cache reset relies on
/// while a mover pod still holds the old claim.
#[tokio::test]
async fn a_claim_that_is_being_deleted_is_not_mounted_or_resized() {
    let mut terminating = central_claim_json("1Gi", "uid-pg");
    terminating["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    let (out, log) = ensure_central(
        Some(terminating.clone()),
        StatusCode::CREATED,
        &central_policy("uid-pg"),
        "2Gi",
    )
    .await;
    assert_eq!(out, CachePvcClaim::Terminating);
    assert!(writes(&log).is_empty(), "{log:?}");

    // The same for an owner-referenced claim.
    let mut terminating = pvc_json("1Gi", Some("1Gi"));
    terminating["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    let (out, log) = ensure_central(
        Some(terminating),
        StatusCode::CREATED,
        &in_namespace(),
        "2Gi",
    )
    .await;
    assert_eq!(out, CachePvcClaim::Terminating);
    assert!(writes(&log).is_empty(), "{log:?}");
}

/// The claim of a policy with many sources records the repository and the
/// source PVC it serves, for the periodic sweep.
#[tokio::test]
async fn a_policy_claim_records_the_repository_and_source_it_serves() {
    let owner = CachePvcOwner::Central {
        kind: crate::io::CentralCacheOwnerKind::SnapshotPolicy {
            repository: "shared".into(),
            source_pvc: Some("data-a".into()),
        },
        namespace: "billing".into(),
        name: "pg".into(),
        uid: "uid-pg".into(),
    };
    let (_, log) = ensure_central(None, StatusCode::CREATED, &owner, "5Gi").await;
    let post = log
        .iter()
        .find(|l| l.starts_with("POST"))
        .expect("the claim is created");
    let created: PersistentVolumeClaim =
        serde_json::from_str(post.splitn(3, ' ').nth(2).expect("POST body")).expect("posted claim");
    let annotations = created.metadata.annotations.expect("annotations");
    assert_eq!(
        annotations
            .get(crate::io::CACHE_REPOSITORY_ANNOTATION)
            .map(String::as_str),
        Some("shared")
    );
    assert_eq!(
        annotations
            .get(crate::io::CACHE_SOURCE_ANNOTATION)
            .map(String::as_str),
        Some("data-a")
    );
}

/// A reset or the sweep retires a claim before it looks for runs in flight
/// (`cache_sweep::retire_and_delete`). From that moment no run may mount it:
/// the claim can be deleted as soon as the runs that existed at the mark end.
#[tokio::test]
async fn a_retired_claim_is_not_mounted_or_resized() {
    for owner in [central_policy("uid-pg"), in_namespace()] {
        let mut retired = match &owner {
            CachePvcOwner::Central { .. } => central_claim_json("1Gi", "uid-pg"),
            CachePvcOwner::Reference(_) => pvc_json("1Gi", Some("1Gi")),
        };
        retired["metadata"]["annotations"] =
            serde_json::json!({ crate::io::CACHE_RETIRED_ANNOTATION: "2026-01-01T00:00:00Z" });
        let (out, log) = ensure_central(Some(retired), StatusCode::CREATED, &owner, "2Gi").await;
        assert_eq!(out, CachePvcClaim::Terminating, "{owner:?}");
        assert!(writes(&log).is_empty(), "{log:?}");
    }
}
