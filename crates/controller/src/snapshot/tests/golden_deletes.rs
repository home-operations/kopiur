//! Everything a deleted `Snapshot` on direct storage writes, from the wave that deletes it
//! to the finalizer going. The golden file was written by the operator from before
//! repositories could be behind a kopia server.
//!
//! `KOPIUR_BLESS=1` rewrites it.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::deletion_world::{World, deleted, job, repository};

const LONG_AGO: &str = "2026-06-01T01:00:00Z";

fn cases() -> Vec<(&'static str, World)> {
    let direct = json!({ "backend": { "s3": { "bucket": "b" } },
                         "encryption": { "passwordSecretRef": { "name": "pw", "key": "pass" } } });
    let world = |spec: Value, jobs: Vec<Value>| World {
        repository: repository(spec, "9f3a"),
        snapshots: vec![deleted("a", "/pvc/a"), deleted("b", "/pvc/b")],
        jobs,
        ..World::default()
    };
    let mut read_only = direct.clone();
    read_only["mode"] = json!("ReadOnly");
    let terminating = |policy: &str| {
        let mut spec = direct.clone();
        spec["onNamespaceDelete"] = json!(policy);
        World {
            terminating: true,
            ..world(spec, vec![])
        }
    };
    vec![
        ("a new wave", world(direct.clone(), vec![])),
        ("a new wave, read-only", world(read_only, vec![])),
        (
            "running",
            world(direct.clone(), vec![job("j", &["a", "b"], "", LONG_AGO)]),
        ),
        (
            "done",
            world(
                direct.clone(),
                vec![job("j", &["a", "b"], "Complete", LONG_AGO)],
            ),
        ),
        (
            "failed",
            world(
                direct.clone(),
                vec![job("j", &["a", "b"], "Failed", LONG_AGO)],
            ),
        ),
        ("namespace deleted, orphan", terminating("Orphan")),
        ("namespace deleted, delete", terminating("Delete")),
    ]
}

#[tokio::test]
async fn a_deletion_on_direct_storage_writes_what_it_always_did() {
    let mut seen: BTreeMap<&str, Value> = BTreeMap::new();
    for (case, world) in cases() {
        let pass = world.reconcile("a").await;
        let writes: Vec<Value> = pass
            .writes
            .iter()
            .map(|(line, body)| json!({ "request": line, "body": body }))
            .collect();
        let action = format!("{:?}", pass.result.expect("the pass succeeds"));
        seen.insert(case, json!({ "writes": writes, "action": action }));
    }
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/snapshot/tests/golden_deletes.json");
    let seen = serde_json::to_value(&seen).unwrap();
    if std::env::var_os("KOPIUR_BLESS").is_some() {
        let text = serde_json::to_string_pretty(&seen).unwrap() + "\n";
        std::fs::write(&file, text).unwrap();
    }
    // By value: a formatter may have been over the file.
    let golden = std::fs::read_to_string(&file).unwrap();
    assert_eq!(seen, serde_json::from_str::<Value>(&golden).unwrap());
}
