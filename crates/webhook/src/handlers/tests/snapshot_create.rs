use super::*;

// --- Snapshot admission for origin=replicated rows (M6 pins, arms from M1) --

/// Decode a response's JSON patch into its op list (empty when no patch).
fn patch_ops(resp: &AdmissionResponse) -> Vec<Value> {
    match &resp.patch {
        None => Vec::new(),
        Some(bytes) => serde_json::from_slice::<Value>(bytes)
            .expect("patch is JSON")
            .as_array()
            .expect("patch is an op array")
            .clone(),
    }
}

#[tokio::test]
async fn replicated_create_is_admitted_with_delete_default_and_no_config_stamp() {
    // The mover mints copy CRs with label origin=replicated, NO policyRef,
    // and deletionPolicy Delete. This pins the admission surface such a row
    // (or a hand-made twin without the explicit deletionPolicy) gets:
    // admitted, deletionPolicy defaulted to Delete, the cleanup finalizer,
    // and NO config-label stamp (the label would enroll it in GFS).
    let req = snapshot_create_request(
        json!({ api::consts::ORIGIN_LABEL: "replicated" }),
        json!({}),
    );
    let resp = dispatch(&req, None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
    let ops = patch_ops(&resp);
    assert!(
        ops.iter()
            .any(|op| op["path"] == "/spec/deletionPolicy" && op["value"] == "Delete"),
        "replicated rows default deletionPolicy: Delete: {ops:?}"
    );
    assert!(
        ops.iter().any(|op| op["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("/metadata/finalizers"))),
        "the cleanup finalizer must be ensured: {ops:?}"
    );
    assert!(
        !ops.iter().any(|op| op["path"]
            .as_str()
            .is_some_and(|p| p.contains("metadata/labels"))),
        "no config-label stamp on a replicated row: {ops:?}"
    );
}

#[tokio::test]
async fn replicated_create_with_explicit_delete_is_admitted_unpatched() {
    // The real mover-minted shape: deletionPolicy already Delete → nothing
    // for the defaulting to do; a policyRef-free spec stamps no label.
    let req = snapshot_create_request(
        json!({ api::consts::ORIGIN_LABEL: "replicated" }),
        json!({ "deletionPolicy": "Delete" }),
    );
    let resp = dispatch(&req, None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
    let ops = patch_ops(&resp);
    assert!(
        !ops.iter().any(|op| op["path"] == "/spec/deletionPolicy"),
        "an explicit deletionPolicy must not be re-defaulted: {ops:?}"
    );
}

#[tokio::test]
async fn replicated_create_with_on_schedule_delete_is_denied() {
    // A replicated copy has no owning SnapshotSchedule; the field is
    // forbidden exactly as for discovered/adopted rows.
    let req = snapshot_create_request(
        json!({ api::consts::ORIGIN_LABEL: "replicated" }),
        json!({ "onScheduleDelete": "Delete" }),
    );
    let resp = dispatch(&req, None).await;
    assert!(!resp.allowed, "onScheduleDelete must be refused");
    let msg = resp.result.message;
    assert!(msg.contains("replicated"), "{msg:?}");
    assert!(msg.contains("onScheduleDelete"), "{msg:?}");
}

// --- Snapshot CREATE against a multi-repo policy (M9, plan B2) --------------

#[tokio::test]
async fn snapshot_create_against_multi_repo_policy_without_pin_is_refused() {
    let client = mock_path_client(vec![("snapshotpolicies", multi_repo_policy_body())]);
    let req = snapshot_create_request(json!({}), json!({ "policyRef": { "name": "nightly" } }));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "unpinned multi-repo child must be refused");
    let msg = resp.result.message;
    assert!(msg.contains("has no spec.repository"), "{msg:?}");
    assert!(msg.contains("kubectl kopiur snapshot now"), "{msg:?}");
}

#[tokio::test]
async fn snapshot_create_with_member_pin_is_admitted() {
    let client = mock_path_client(vec![("snapshotpolicies", multi_repo_policy_body())]);
    let req = snapshot_create_request(
        json!({}),
        json!({
            "policyRef": { "name": "nightly" },
            "repository": { "kind": "Repository", "name": "a" },
        }),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}

#[tokio::test]
async fn snapshot_create_with_non_member_pin_is_refused_naming_the_set() {
    let client = mock_path_client(vec![("snapshotpolicies", multi_repo_policy_body())]);
    let req = snapshot_create_request(
        json!({}),
        json!({
            "policyRef": { "name": "nightly" },
            "repository": { "kind": "Repository", "name": "zzz" },
        }),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "non-member pin must be refused");
    let msg = resp.result.message;
    assert!(msg.contains("Repository/billing/zzz"), "{msg:?}");
    assert!(msg.contains("does not list it"), "{msg:?}");
    assert!(
        msg.contains("Repository/billing/a") && msg.contains("ClusterRepository/b"),
        "the valid set must be named: {msg:?}"
    );
}

#[tokio::test]
async fn replicated_copy_cr_never_enters_the_pin_branch() {
    // A `SnapshotReplication` copy CR carries a pin but NO policyRef — the
    // refusal branch is policyRef-gated, so it must be admitted untouched
    // even with a client that would serve a multi-repo policy.
    let client = mock_path_client(vec![("snapshotpolicies", multi_repo_policy_body())]);
    let req = snapshot_create_request(
        json!({ api::consts::ORIGIN_LABEL: "replicated" }),
        json!({
            "repository": { "kind": "ClusterRepository", "name": "offsite" },
            "deletionPolicy": "Delete",
        }),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}

#[tokio::test]
async fn snapshot_create_degrades_to_admit_when_the_policy_get_fails() {
    // The unmatched route serves a body that does not decode as a
    // SnapshotPolicy → the best-effort GET fails → admit (the controller's
    // effective_repository_ref backstop reports the same error at
    // reconcile).
    let client = mock_path_client(vec![]);
    let req = snapshot_create_request(json!({}), json!({ "policyRef": { "name": "nightly" } }));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}
