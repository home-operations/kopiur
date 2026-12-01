use super::*;

// --- a central Restore owns its claims the same way --------------------------

/// A `Restore` of another namespace, under central execution.
fn central_restore(uid: &str) -> CachePvcOwner {
    CachePvcOwner::Central {
        kind: crate::io::CentralCacheOwnerKind::Restore,
        namespace: "billing".into(),
        name: "pg-restore".into(),
        uid: uid.into(),
    }
}

/// The `Restore` `billing/pg-restore` as the API server stores it once it runs
/// centrally: UID `uid-restore`, carrying the central cleanup finalizer.
fn live_restore() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": crate::consts::API_VERSION, "kind": "Restore",
        "metadata": {
            "name": "pg-restore", "namespace": "billing", "uid": "uid-restore",
            "finalizers": [kopiur_api::consts::RESTORE_CENTRAL_CLEANUP_FINALIZER],
        },
    })
}

/// The claim of a central restore mover is marked with the `Restore`'s UID,
/// which is the label the `Restore`'s cleanup finalizer deletes by, and the
/// `Restore` (not a `SnapshotPolicy`) is what is read back.
#[tokio::test]
async fn a_central_restores_claim_carries_the_restore_uid_and_is_kept_while_it_is_live() {
    let (out, log) = ensure_central_of(
        None,
        Some(live_restore()),
        StatusCode::CREATED,
        &central_restore("uid-restore"),
        "5Gi",
    )
    .await;
    assert_eq!(ensured(out).capacity, "5Gi");
    let post = log
        .iter()
        .find(|l| l.starts_with("POST"))
        .expect("the claim is created");
    let created: PersistentVolumeClaim =
        serde_json::from_str(post.splitn(3, ' ').nth(2).expect("POST body")).expect("posted claim");
    assert_eq!(created.metadata.owner_references, None);
    let labels = created.metadata.labels.as_ref().expect("labels");
    assert_eq!(
        labels
            .get(crate::io::CENTRAL_RESTORE_UID_LABEL)
            .map(String::as_str),
        Some("uid-restore")
    );
    assert!(
        !labels.contains_key(CENTRAL_POLICY_UID_LABEL),
        "a restore's claim must not look like a policy's: {labels:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.starts_with("GET") && l.contains("/namespaces/billing/restores/pg-restore")),
        "the Restore is read back: {log:?}"
    );
    assert!(!log.iter().any(|l| l.starts_with("DELETE")), "{log:?}");
}

/// A `Restore` that is being deleted, or that is not (or not yet) a central one,
/// runs no cleanup for a claim created now.
#[tokio::test]
async fn a_claim_created_for_a_restore_that_cannot_reap_it_is_deleted_again() {
    let mut deleting = live_restore();
    deleting["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    let mut unfinalized = live_restore();
    unfinalized["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("finalizers");
    for (what, restore) in [
        ("a deleted Restore", None),
        ("a Restore being deleted", Some(deleting)),
        ("a Restore without its central finalizer", Some(unfinalized)),
    ] {
        let (out, log) = ensure_central_of(
            None,
            restore,
            StatusCode::CREATED,
            &central_restore("uid-restore"),
            "5Gi",
        )
        .await;
        assert_eq!(out, CachePvcClaim::Orphaned, "{what}");
        assert!(
            log.last().is_some_and(|l| l.starts_with("DELETE")
                && l.contains(r#""preconditions":{"uid":"pvc-created"}"#)),
            "{what}: the created claim is deleted: {log:?}"
        );
    }
}

/// A restore and a policy never share a claim, even under one name and one UID
/// string: each kind recognizes only its own label.
#[tokio::test]
async fn a_central_restore_never_touches_a_policys_claim() {
    let (out, log) = ensure_central_of(
        Some(central_claim_json("1Gi", "uid-restore")),
        Some(live_restore()),
        StatusCode::CREATED,
        &central_restore("uid-restore"),
        "2Gi",
    )
    .await;
    assert_eq!(out, CachePvcClaim::Foreign);
    assert!(writes(&log).is_empty(), "{log:?}");
}
