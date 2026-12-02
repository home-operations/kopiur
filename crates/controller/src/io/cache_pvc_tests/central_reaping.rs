use super::*;

// --- #760 review: the claim must not outlive its policy ---------------------

#[test]
fn a_central_owner_reaps_its_claims_only_while_it_is_live_and_finalized() {
    use crate::io::central_owner_reaps;
    let finalizer = crate::consts::POLICY_CLEANUP_FINALIZER;
    let meta = |v: serde_json::Value| -> kube::core::ObjectMeta {
        serde_json::from_value(v["metadata"].clone()).expect("ObjectMeta")
    };
    assert!(central_owner_reaps(
        &meta(live_policy()),
        "uid-pg",
        finalizer
    ));
    // A re-created owner of the same name is a different owner.
    assert!(!central_owner_reaps(
        &meta(live_policy()),
        "uid-old",
        finalizer
    ));
    let mut deleting = live_policy();
    deleting["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    assert!(!central_owner_reaps(&meta(deleting), "uid-pg", finalizer));
    // No cleanup finalizer yet: deleting the owner now would run no cleanup.
    // Another kind's finalizer does not count.
    assert!(!central_owner_reaps(
        &meta(live_policy()),
        "uid-pg",
        kopiur_api::consts::RESTORE_CENTRAL_CLEANUP_FINALIZER
    ));
    let mut bare = live_policy();
    bare["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("finalizers");
    assert!(!central_owner_reaps(&meta(bare), "uid-pg", finalizer));
}

/// The policy's finalizer lists and deletes its central claims once. A run that
/// was launched from a stale view of the policy can create the claim after that
/// list, and nothing would ever delete it. So the policy is read back from the
/// API server after the claim exists, and a claim without a live owner is
/// deleted again, by UID.
#[tokio::test]
async fn a_claim_created_for_a_policy_that_cannot_reap_it_is_deleted_again() {
    let mut deleting = live_policy();
    deleting["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    let mut replaced = live_policy();
    replaced["metadata"]["uid"] = "uid-new".into();
    let mut unfinalized = live_policy();
    unfinalized["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("finalizers");
    for (what, policy) in [
        ("a deleted policy", None),
        ("a policy being deleted", Some(deleting)),
        ("a re-created policy", Some(replaced)),
        ("a policy without its finalizer", Some(unfinalized)),
    ] {
        let (out, log) = ensure_central_of(
            None,
            policy,
            StatusCode::CREATED,
            &central_policy("uid-pg"),
            "5Gi",
        )
        .await;
        assert_eq!(out, CachePvcClaim::Orphaned, "{what}");
        let order: Vec<&str> = log
            .iter()
            .map(|l| l.split(' ').next().unwrap_or_default())
            .collect();
        assert_eq!(
            order,
            ["GET", "POST", "GET", "DELETE"],
            "{what}: the policy is read AFTER the create: {log:?}"
        );
        assert!(
            log[2].contains("/namespaces/billing/snapshotpolicies/pg"),
            "{what}: {}",
            log[2]
        );
        assert!(
            log[3].contains("/namespaces/kopiur-system/persistentvolumeclaims/kopiur-cache-pg")
                && log[3].contains(r#""preconditions":{"uid":"pvc-created"}"#),
            "{what}: exactly the created claim is deleted: {}",
            log[3]
        );
    }
}

/// The same holds for a claim that already exists: a previous pass may have
/// failed between the create and the delete above.
#[tokio::test]
async fn an_existing_claim_of_a_policy_that_cannot_reap_it_is_deleted() {
    let (out, log) = ensure_central_of(
        Some(central_claim_json("1Gi", "uid-pg")),
        None,
        StatusCode::CREATED,
        &central_policy("uid-pg"),
        "1Gi",
    )
    .await;
    assert_eq!(out, CachePvcClaim::Orphaned);
    let deletes: Vec<&String> = log.iter().filter(|l| l.starts_with("DELETE")).collect();
    assert_eq!(deletes.len(), 1, "{log:?}");
    assert!(
        deletes[0].contains(r#""preconditions":{"uid":"pvc-stored"}"#),
        "{}",
        deletes[0]
    );
}

/// An owner-referenced claim needs no such check: the garbage collector
/// deletes it with its owner. No `SnapshotPolicy` is read.
#[tokio::test]
async fn an_owner_referenced_claim_reads_no_policy() {
    let (out, log) =
        ensure_central_of(None, None, StatusCode::CREATED, &in_namespace(), "5Gi").await;
    assert!(matches!(out, CachePvcClaim::Ensured(_)), "{out:?}");
    assert!(
        !log.iter().any(|l| l.contains("snapshotpolicies")),
        "{log:?}"
    );
    assert!(!log.iter().any(|l| l.starts_with("DELETE")), "{log:?}");
}
