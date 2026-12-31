//! Verify work specs on direct storage, byte for byte as they were before
//! snapshots could be recorded under another name.

use serde_json::json;

use super::*;
use crate::test_fixtures::{direct_repo, in_cluster_east, policy, selector_source, stream_source};

const GOLDEN: [(&str, &str); 8] = [
    (
        "pvc",
        r#"{"version":1,"operation":{"verify":{"tier":{"quick":{}}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "selector member",
        r#"{"version":1,"operation":{"verify":{"tier":{"quick":{}}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data-0"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "stream",
        r#"{"version":1,"operation":{"verify":{"tier":{"quick":{}}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/stream/dump.sql"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "no sources",
        r#"{"version":1,"operation":{"verify":{"tier":{"quick":{}}}},"identity":{"username":"pg","hostname":"billing","sourcePath":""},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "nfs root",
        r#"{"version":1,"operation":{"verify":{"tier":{"quick":{}}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "override",
        r#"{"version":1,"operation":{"verify":{"tier":{"quick":{}}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/srv/a:b c"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "shared across clusters",
        r#"{"version":1,"operation":{"verify":{"tier":{"quick":{}}}},"identity":{"username":"pg","hostname":"billing.east","sourcePath":"/pvc/data"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "deep",
        r#"{"version":1,"operation":{"verify":{"tier":{"deep":{"scratchPath":"/scratch"}}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"SnapshotPolicy","name":"pg","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
];

#[test]
fn verify_work_specs_on_direct_storage_are_unchanged() {
    use VerifyTierKind::{Deep, Quick};
    let pvc = || json!([{ "pvc": { "name": "data" } }]);
    let nfs = json!([{ "nfs": { "server": "nas", "path": "/" } }]);
    let moved = json!([{ "pvc": { "name": "data" }, "sourcePathOverride": "/srv/a:b c" }]);
    let runs = [
        (pvc(), None, direct_repo(), Quick),
        (selector_source(), Some("/pvc/data-0"), direct_repo(), Quick),
        (stream_source(), None, direct_repo(), Quick),
        (json!([]), None, direct_repo(), Quick),
        (nfs, None, direct_repo(), Quick),
        (moved, None, direct_repo(), Quick),
        (pvc(), None, in_cluster_east(direct_repo()), Quick),
        (pvc(), None, direct_repo(), Deep),
    ];
    let verification = verification(Some("0 4 * * *"), Some("0 5 * * 0"));
    for ((sources, path, repo, tier), (name, golden)) in runs.into_iter().zip(GOLDEN) {
        let spec = build_verify_work_spec(
            &policy("pg", sources),
            &repo,
            "billing",
            "pg",
            &verification,
            tier,
            None,
            path,
            None,
        )
        .unwrap();
        assert_eq!(serde_json::to_string(&spec).unwrap(), golden, "{name}");
    }
}
