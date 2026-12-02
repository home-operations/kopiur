use super::*;

fn snapshot(status: serde_json::Value) -> Snapshot {
    cr(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "ns" },
        "spec": { "policyRef": { "name": "p" } },
        "status": status
    }))
}

#[test]
fn snapshot_kopia_id_reads_status_or_empty() {
    let s = snapshot(serde_json::json!({ "snapshot": {
        "kopiaSnapshotID": "k123",
        "identity": { "username": "u", "hostname": "h" }
    } }));
    assert_eq!(snapshot_kopia_id(&s), "k123");
    assert_eq!(snapshot_kopia_id(&snapshot(serde_json::json!({}))), "");
}

#[test]
fn row_identity_formats_user_host_path() {
    let s = snapshot(serde_json::json!({ "snapshot": {
        "kopiaSnapshotID": "k1",
        "identity": { "username": "u", "hostname": "h", "sourcePath": "/data" }
    } }));
    assert_eq!(row_identity(&s), "u@h:/data");
    let no_path = snapshot(serde_json::json!({ "snapshot": {
        "kopiaSnapshotID": "k1",
        "identity": { "username": "u", "hostname": "h" }
    } }));
    assert_eq!(row_identity(&no_path), "u@h:");
    assert_eq!(row_identity(&snapshot(serde_json::json!({}))), "@:");
}

#[test]
fn discovered_selector_uses_origin_and_repository_uid_labels() {
    assert_eq!(
        discovered_selector("uid-1"),
        "kopiur.home-operations.com/origin=discovered,\
         kopiur.home-operations.com/repository-uid=uid-1"
    );
}
