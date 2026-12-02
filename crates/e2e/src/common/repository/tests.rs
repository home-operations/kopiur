use super::*;

const CONFIG_LABEL: &str = "kopiur.home-operations.com/config";

#[test]
fn snapshot_json_unlabelled_has_no_config_label() {
    let bare = snapshot_json_unlabelled("ns", "snap", "pol", serde_json::json!({}));
    assert!(
        bare.pointer(&format!(
            "/metadata/labels/{}",
            CONFIG_LABEL.replace('/', "~1")
        ))
        .is_none(),
        "an unlabelled manual Snapshot must stay outside GFS retention: {bare}"
    );
    assert!(bare.get("metadata").and_then(|m| m.get("labels")).is_none());
    assert_eq!(bare["spec"]["policyRef"]["name"], "pol");
    assert_eq!(bare["metadata"]["namespace"], "ns");
    assert!(
        bare["spec"].get("deletionPolicy").is_none(),
        "deletionPolicy must come only from extra_spec: {bare}"
    );

    let retained = snapshot_json_unlabelled("ns", "snap", "pol", retain());
    assert_eq!(retained["spec"]["deletionPolicy"], "Retain");
    assert!(
        retained
            .get("metadata")
            .and_then(|m| m.get("labels"))
            .is_none()
    );
}

#[test]
fn snapshot_json_keeps_config_label_and_retain() {
    let v = snapshot_json("ns", "snap", "pol", serde_json::json!({}));
    assert_eq!(v["metadata"]["labels"][CONFIG_LABEL], "pol");
    assert_eq!(v["spec"]["deletionPolicy"], "Retain");
}

#[test]
fn snapshot_policy_json_for_pvc_sets_source() {
    let v = snapshot_policy_json_for_pvc(
        "ns",
        "p",
        "Repository",
        "r",
        "my-src",
        serde_json::json!({}),
    );
    assert_eq!(v["spec"]["sources"][0]["pvc"]["name"], "my-src");
    assert_eq!(v["spec"]["copyMethod"], "Direct");
    assert_eq!(v["spec"]["retention"]["keepLatest"], 5);
    let default = snapshot_policy_json("ns", "p", "Repository", "r", serde_json::json!({}));
    assert_eq!(default["spec"]["sources"][0]["pvc"]["name"], "e2e-src");
}
