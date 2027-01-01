//! Work specs on direct storage, byte for byte as they were before snapshots
//! could be recorded under another name.

use serde_json::json;

use super::*;
use crate::test_fixtures::{direct_repo, in_cluster_east, policy, selector_source, stream_source};

const GOLDEN: [(&str, &str); 5] = [
    (
        "pvc",
        r#"{"version":1,"operation":{"snapshot":{"sourcePath":"/pvc/data","tags":{"kopiur:config":"pg"},"policy":{"ignore":["/lost+found","System Volume Information","$RECYCLE.BIN","@eaDir",".snapshot"]}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"Snapshot","name":"b1","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "selector member",
        r#"{"version":1,"operation":{"snapshot":{"sourcePath":"/pvc/data-0","tags":{"kopiur:config":"pg"},"policy":{"ignore":["/lost+found","System Volume Information","$RECYCLE.BIN","@eaDir",".snapshot"]}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data-0"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"Snapshot","name":"b1","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "nfs root",
        r#"{"version":1,"operation":{"snapshot":{"sourcePath":"/nfs","tags":{"kopiur:config":"pg"},"policy":{"ignore":["/lost+found","System Volume Information","$RECYCLE.BIN","@eaDir",".snapshot"]}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"Snapshot","name":"b1","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "stream",
        r#"{"version":1,"operation":{"snapshot":{"sourcePath":"/stream/dump.sql","stdin":{"namespace":"billing","podSelector":"app=pg","command":["pg_dumpall"],"fileName":"dump.sql","timeoutSeconds":3600},"tags":{"kopiur:config":"pg"},"policy":{"ignore":["/lost+found","System Volume Information","$RECYCLE.BIN","@eaDir",".snapshot"]}}},"identity":{"username":"pg","hostname":"billing","sourcePath":"/stream/dump.sql"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"Snapshot","name":"b1","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
    (
        "override, shared across clusters",
        r#"{"version":1,"operation":{"snapshot":{"sourcePath":"/srv/a:b c","tags":{"kopiur:config":"pg"},"policy":{"ignore":["/lost+found","System Volume Information","$RECYCLE.BIN","@eaDir",".snapshot"]}}},"identity":{"username":"pg","hostname":"billing.east","sourcePath":"/srv/a:b c"},"repository":{"s3":{"bucket":"b"}},"targetRef":{"apiVersion":"kopiur.home-operations.com/v1alpha1","kind":"Snapshot","name":"b1","namespace":"billing"},"hookPlan":{"pre":[],"post":[]},"options":{"progressIntervalSecs":5},"cache":{}}"#,
    ),
];

#[test]
fn backup_work_specs_on_direct_storage_are_unchanged() {
    let mut member = dummy_backup();
    member.spec.source = Some(
        serde_json::from_value(json!({
            "sourceIndex": 0, "target": { "pvc": { "namespace": "billing", "name": "data-0" } },
        }))
        .unwrap(),
    );
    let runs = [
        (
            dummy_backup(),
            json!([{ "pvc": { "name": "data" } }]),
            direct_repo(),
        ),
        (member, selector_source(), direct_repo()),
        (
            dummy_backup(),
            json!([{ "nfs": { "server": "nas", "path": "/" } }]),
            direct_repo(),
        ),
        (dummy_backup(), stream_source(), direct_repo()),
        (
            dummy_backup(),
            json!([{ "pvc": { "name": "data" }, "sourcePathOverride": "/srv/a:b c" }]),
            in_cluster_east(direct_repo()),
        ),
    ];
    for ((backup, sources, repo), (name, golden)) in runs.into_iter().zip(GOLDEN) {
        let (spec, ..) =
            build_backup_run(&backup, &policy("pg", sources), &repo, "billing", "b1").unwrap();
        assert_eq!(serde_json::to_string(&spec).unwrap(), golden, "{name}");
    }
}
