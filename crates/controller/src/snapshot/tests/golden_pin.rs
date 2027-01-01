//! The work spec of a pin on direct storage, read off the Job it creates, byte for
//! byte as it was before snapshots could be recorded under another name.

use serde_json::json;

use super::*;
use crate::test_fixtures::{policy, recording_context};

const GOLDEN: &str = r#"{"version":1,"operation":{"snapshotPin":{"snapshotId":"k1","pin":true,"anchor":{"sourcePath":"/pvc/data","startTime":"2026-06-01T00:00:00Z","username":"pg","hostname":"billing.east"}}},"identity":{"username":"pg","hostname":"billing.east","sourcePath":"/pvc/data"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"Snapshot","name":"b1","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#;

#[tokio::test]
async fn a_pins_work_spec_on_direct_storage_is_unchanged() {
    let mut backup = dummy_backup();
    backup.metadata.namespace = Some("billing".into());
    backup.metadata.uid = Some("uid-b1".into());
    backup.spec.pin = true;
    backup.spec.policy_ref = Some(serde_json::from_value(json!({ "name": "pg" })).unwrap());
    backup.status = serde_json::from_value(json!({
        "phase": "Succeeded",
        "timing": { "startTime": "2026-06-01T00:00:00Z" },
        "snapshot": { "kopiaSnapshotID": "k1", "identity": {
            "username": "pg", "hostname": "billing.east", "sourcePath": "/pvc/data" } },
    }))
    .unwrap();
    let config = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    let (ctx, writes) = recording_context(vec![
        ("snapshotpolicies", serde_json::to_value(config).unwrap()),
        ("snapshots", serde_json::to_value(&backup).unwrap()),
        (
            "repositories",
            json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
                    "metadata": { "name": "nas", "namespace": "billing", "uid": "uid-nas" },
                    "spec": { "backend": { "s3": { "bucket": "b" } },
                              "identityDefaults": { "cluster": "east" },
                              "encryption": { "passwordSecretRef": { "name": "pw" } } },
                    "status": { "phase": "Ready" } }),
        ),
        (
            "secrets",
            json!({ "apiVersion": "v1", "kind": "Secret",
                    "metadata": { "name": "pw", "namespace": "billing" }, "data": {} }),
        ),
    ]);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "billing");
    reconcile_pin(&backup, &ctx, &api, "billing", "b1", Origin::Manual)
        .await
        .unwrap();
    let writes = writes.lock().unwrap();
    let env = |v: &serde_json::Value| {
        v["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    let spec = writes
        .iter()
        .flat_map(|(_, _, body)| env(body))
        .find_map(|e| {
            e["value"]
                .as_str()
                .filter(|v| v.contains("snapshotPin"))
                .map(String::from)
        })
        .unwrap_or_else(|| panic!("no pin Job in {writes:?}"));
    assert_eq!(spec, GOLDEN);
}
