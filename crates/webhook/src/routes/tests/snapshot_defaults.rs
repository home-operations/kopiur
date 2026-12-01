use super::*;

#[tokio::test]
async fn manual_backup_defaults_delete_and_finalizer() {
    let body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "policyRef": { "name": "c" } }),
    );
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
    let patch = decode_patch(&v);
    let has_dp = patch.iter().any(|op| {
        op["op"] == "add" && op["path"] == "/spec/deletionPolicy" && op["value"] == "Delete"
    });
    let has_fin = patch.iter().any(|op| {
        op["op"] == "add"
            && op["path"] == "/metadata/finalizers"
            && op["value"][0] == "kopiur.home-operations.com/snapshot-cleanup"
    });
    assert!(has_dp, "expected Delete default: {patch:?}");
    assert!(has_fin, "expected finalizer add: {patch:?}");
}

#[tokio::test]
async fn manual_backup_create_stamps_config_label_alongside_other_defaults() {
    // A raw-`kubectl apply`'d manual Snapshot with `policyRef` (no ORIGIN_LABEL,
    // no pre-existing config label) must get CONFIG_LABEL stamped on CREATE,
    // alongside the existing finalizer/deletionPolicy defaults.
    let body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "policyRef": { "name": "nightly" } }),
    );
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
    let patch = decode_patch(&v);
    let has_label = patch.iter().any(|op| {
        op["op"] == "add"
            && op["path"] == "/metadata/labels"
            && op["value"]["kopiur.home-operations.com/config"] == "nightly"
    });
    let has_dp = patch.iter().any(|op| {
        op["op"] == "add" && op["path"] == "/spec/deletionPolicy" && op["value"] == "Delete"
    });
    let has_fin = patch.iter().any(|op| {
        op["op"] == "add"
            && op["path"] == "/metadata/finalizers"
            && op["value"][0] == "kopiur.home-operations.com/snapshot-cleanup"
    });
    assert!(has_label, "expected config label stamp: {patch:?}");
    assert!(has_dp, "expected Delete default: {patch:?}");
    assert!(has_fin, "expected finalizer add: {patch:?}");
}

#[tokio::test]
async fn manual_backup_update_does_not_stamp_config_label() {
    // CONFIG_LABEL stamping is CREATE-only by design (no controller-side
    // backfill of pre-existing CRs — see `handlers::config_label_stamp`).
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "policyRef": { "name": "nightly" } }),
    );
    body["request"]["operation"] = json!("UPDATE");
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
    let patch = decode_patch(&v);
    // The origin-aware deletionPolicy default applies regardless of operation,
    // so the patch is non-empty — proving this isn't a vacuous check.
    assert!(
        patch.iter().any(|op| op["path"] == "/spec/deletionPolicy"),
        "expected a non-empty patch to make this a meaningful assertion: {patch:?}"
    );
    let touches_labels = patch.iter().any(|op| {
        op["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("/metadata/labels"))
    });
    assert!(
        !touches_labels,
        "UPDATE must not stamp the config label: {patch:?}"
    );
}

#[tokio::test]
async fn deleting_backup_is_not_refinalized() {
    // Regression: the mutating webhook re-added the snapshot-cleanup finalizer
    // on EVERY admission, including the UPDATE the controller issues to REMOVE
    // it during deletion. That made removal a no-op, so the finalizer never
    // cleared and the Snapshot CR was never garbage-collected. An object already
    // being deleted (deletionTimestamp set) must NOT get the finalizer re-added.
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "policyRef": { "name": "c" }, "deletionPolicy": "Delete" }),
    );
    body["request"]["operation"] = json!("UPDATE");
    body["request"]["object"]["metadata"]["deletionTimestamp"] = json!("2026-06-08T00:00:00Z");
    body["request"]["object"]["metadata"]["finalizers"] =
        json!(["kopiur.home-operations.com/snapshot-cleanup"]);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
    // deletionPolicy is already set, so the only op the webhook could emit is the
    // finalizer re-add — which must NOT happen. No patch at all is the expected
    // outcome; if a patch is present it must not touch finalizers.
    if v["response"]["patch"].is_array() {
        let patch = decode_patch(&v);
        let touches_finalizers = patch.iter().any(|op| {
            op["path"]
                .as_str()
                .is_some_and(|p| p.starts_with("/metadata/finalizers"))
        });
        assert!(
            !touches_finalizers,
            "a deleting Snapshot must not have its finalizer re-added: {patch:?}"
        );
    }
}

#[tokio::test]
async fn discovered_backup_with_delete_is_denied() {
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "deletionPolicy": "Delete" }),
    );
    // Mark origin=discovered via the canonical label.
    body["request"]["object"]["metadata"]["labels"] =
        json!({ "kopiur.home-operations.com/origin": "discovered" });
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("Retain"), "msg was: {msg}");
}

#[tokio::test]
async fn discovered_backup_defaults_retain() {
    let mut body = review_body("Snapshot", "billing", "u", json!({}));
    body["request"]["object"]["metadata"]["labels"] =
        json!({ "kopiur.home-operations.com/origin": "discovered" });
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
    let patch = decode_patch(&v);
    let has_retain = patch
        .iter()
        .any(|op| op["path"] == "/spec/deletionPolicy" && op["value"] == "Retain");
    assert!(
        has_retain,
        "expected Retain default for discovered: {patch:?}"
    );
}
