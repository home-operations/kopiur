//! What a restore on direct storage asks the mover for, byte for byte as it was
//! before snapshots could be recorded under another name.

use serde_json::{Value, json};

use super::*;
use crate::test_fixtures::{policy, selector_source, stream_source};

const GOLDEN: [(&str, &str); 7] = [
    (
        "pvc",
        r#"{"username":"pg","hostname":"billing","sourcePath":"/pvc/data","offset":0,"onMissing":"Continue"}"#,
    ),
    (
        "selector member",
        r#"{"username":"pg","hostname":"billing","sourcePath":"/pvc/data-0","offset":0,"onMissing":"Continue"}"#,
    ),
    (
        "stream",
        r#"{"username":"pg","hostname":"billing","sourcePath":"/stream/dump.sql","offset":0,"onMissing":"Continue"}"#,
    ),
    (
        "no sources",
        r#"{"username":"pg","hostname":"billing","offset":0,"onMissing":"Continue"}"#,
    ),
    (
        "identity",
        r#"{"username":"u","hostname":"h","sourcePath":"/x","offset":0,"onMissing":"Fail"}"#,
    ),
    (
        "identity, any path",
        r#"{"username":"u","hostname":"h","offset":0,"onMissing":"Fail"}"#,
    ),
    (
        "identity, blank path",
        r#"{"username":"u","hostname":"h","sourcePath":"","offset":0,"onMissing":"Fail"}"#,
    ),
];

/// A context whose API server holds the direct repository `billing/nas` and the
/// policy `billing/pg` with `sources`.
fn ctx(sources: Value) -> Context {
    Context::test_context(kopiur_testkit::path_client(
        vec![
            (
                "/snapshotpolicies/pg",
                serde_json::to_value(policy("pg", sources)).unwrap(),
            ),
            (
                "/repositories/nas",
                json!({
                    "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
                    "metadata": { "name": "nas", "namespace": "billing", "uid": "u" },
                    "spec": { "backend": { "s3": { "bucket": "b" } },
                              "encryption": { "passwordSecretRef": { "name": "pw" } } },
                }),
            ),
        ],
        "billing",
    ))
}

#[tokio::test]
async fn restore_selectors_on_direct_storage_are_unchanged() {
    let from_policy = json!({ "fromPolicy": { "name": "pg" } });
    let volume = Some("data-0");
    let runs = [
        (
            json!([{ "pvc": { "name": "data" } }]),
            from_policy.clone(),
            volume,
        ),
        (selector_source(), from_policy.clone(), volume),
        (stream_source(), from_policy.clone(), None),
        (json!([]), from_policy, volume),
        (
            json!([]),
            json!({ "identity": { "username": "u", "hostname": "h", "sourcePath": "/x" } }),
            volume,
        ),
        (
            json!([]),
            json!({ "identity": { "username": "u", "hostname": "h" } }),
            volume,
        ),
        (
            json!([]),
            json!({ "identity": { "username": "u", "hostname": "h", "sourcePath": "" } }),
            volume,
        ),
    ];
    for ((sources, source, volume), (name, golden)) in runs.into_iter().zip(GOLDEN) {
        let restore: Restore = serde_json::from_value(json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
            "metadata": { "name": "r", "namespace": "billing" },
            "spec": { "repository": { "name": "nas" }, "source": source,
                      "target": { "pvcRef": { "name": "data-0" } } },
        }))
        .unwrap();
        let target = volume.map(|name| kopiur_api::snapshot::PvcTargetRef {
            namespace: "billing".into(),
            name: name.into(),
        });
        let resolution = resolve_snapshot(
            &ctx(sources),
            &restore,
            "billing",
            0,
            target.as_ref(),
            &mut PassCache::default(),
        )
        .await
        .unwrap();
        let SourceResolution::Resolved(Some(ResolveOutcome::Deferred(selector))) = resolution
        else {
            panic!("{name}: not deferred to the mover");
        };
        assert_eq!(serde_json::to_string(&selector).unwrap(), golden, "{name}");
    }
}
