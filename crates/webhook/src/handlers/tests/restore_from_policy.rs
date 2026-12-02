use super::*;

// --- Restore fromPolicy repository selection (M9, plan B8) ------------------

#[tokio::test]
async fn from_policy_restore_against_multi_repo_policy_requires_selection() {
    let client = mock_path_client(vec![("snapshotpolicies", multi_repo_policy_body())]);
    let resp = dispatch(
        &restore_create_request(from_policy_restore(None)),
        Some(&client),
    )
    .await;
    assert!(
        !resp.allowed,
        "selection-free multi-repo restore must be refused"
    );
    let msg = resp.result.message;
    assert!(
        msg.contains("set restore spec.repository to one of"),
        "{msg:?}"
    );
    assert!(
        msg.contains("Repository/billing/a") && msg.contains("ClusterRepository/b"),
        "the valid set must be named: {msg:?}"
    );
}

#[tokio::test]
async fn from_policy_restore_with_member_selection_is_admitted() {
    let client = mock_path_client(vec![("snapshotpolicies", multi_repo_policy_body())]);
    let spec = from_policy_restore(Some(json!({ "kind": "Repository", "name": "a" })));
    let resp = dispatch(&restore_create_request(spec), Some(&client)).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}

#[tokio::test]
async fn from_policy_restore_with_non_member_selection_is_refused() {
    let client = mock_path_client(vec![("snapshotpolicies", multi_repo_policy_body())]);
    let spec = from_policy_restore(Some(json!({ "kind": "Repository", "name": "zzz" })));
    let resp = dispatch(&restore_create_request(spec), Some(&client)).await;
    assert!(!resp.allowed, "non-member selection must be refused");
    let msg = resp.result.message;
    assert!(msg.contains("Repository/billing/zzz"), "{msg:?}");
    assert!(
        msg.contains("not a repository of SnapshotPolicy"),
        "{msg:?}"
    );
}

#[tokio::test]
async fn from_policy_restore_membership_applies_to_single_repo_policies_too() {
    // Audit m4: an explicit spec.repository on a fromPolicy restore used to
    // be validated against nothing — a typo silently read the wrong
    // repository. The membership check applies to the single-repo shape.
    let single = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "billing" },
        "spec": {
            "repository": { "kind": "Repository", "name": "a" },
            "sources": [ { "pvc": { "name": "data" } } ],
        }
    });
    let client = mock_path_client(vec![("snapshotpolicies", single)]);
    let spec = from_policy_restore(Some(json!({ "kind": "Repository", "name": "typo" })));
    let resp = dispatch(&restore_create_request(spec), Some(&client)).await;
    assert!(
        !resp.allowed,
        "single-repo non-member selection must be refused"
    );
    assert!(
        resp.result.message.contains("Repository/billing/typo"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn from_policy_restore_degrades_to_admit_without_a_client() {
    let resp = dispatch(&restore_create_request(from_policy_restore(None)), None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}
