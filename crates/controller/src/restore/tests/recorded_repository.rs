//! The catalog search only considers rows of the repository the restore reads from.
//! A policy with two repositories has a row of the same name in each, and a snapshot
//! ID of one means nothing in the other.

use serde_json::{Value, json};

use super::*;
use crate::test_fixtures::{
    direct_repo, named, policy, recording_context, server_repo, written_condition,
};

/// A row `pg@billing:/pvc/data` of snapshot `id`, taken on day `day`, with `more`
/// merged over the object.
fn row(id: &str, day: u8, more: Value) -> Value {
    let mut row = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
        "metadata": { "name": id, "namespace": "billing" }, "spec": {},
        "status": {
            "snapshot": { "kopiaSnapshotID": id, "identity": {
                "username": "pg", "hostname": "billing", "sourcePath": "/pvc/data" } },
            "timing": { "endTime": format!("2026-06-0{day}T00:00:00Z") },
            "recorded": { "schema": 1, "src": "explicit", "uid": 1000 },
        },
    });
    for (section, fields) in more.as_object().unwrap() {
        for (k, v) in fields.as_object().unwrap() {
            row[section][k] = v.clone();
        }
    }
    row
}

/// A row as each writer leaves it: a finished run, a run just minted, a discovered
/// row, and one that only has the labels yet.
fn ways_to_name(repository: &str) -> [Value; 4] {
    let rref = json!({ "kind": "Repository", "name": repository, "namespace": "billing" });
    [
        json!({ "status": { "resolved": { "repository": rref } } }),
        json!({ "spec": { "repository": { "name": repository } } }),
        json!({ "metadata": { "ownerReferences": [{
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
            "name": repository, "uid": format!("uid-{repository}") }] } }),
        json!({ "metadata": { "labels": {
            "kopiur.home-operations.com/repository-uid": format!("uid-{repository}") } } }),
    ]
}

#[test]
fn a_row_belongs_to_the_repository_it_names() {
    for repo in [direct_repo(), server_repo("Login")] {
        let nas = named("nas", repo);
        for (ours, theirs) in ways_to_name("nas").into_iter().zip(ways_to_name("offsite")) {
            let belongs = |more: &Value| {
                let row = serde_json::from_value(row("k", 1, more.clone())).unwrap();
                row_is_in_repository(&nas, &row)
            };
            assert!(belongs(&ours), "{ours}");
            assert!(!belongs(&theirs), "{theirs}");
        }
        let unnamed = serde_json::from_value(row("k", 1, json!({}))).unwrap();
        assert!(!row_is_in_repository(&nas, &unnamed));
    }
}

fn repository(name: &str) -> Value {
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
        "metadata": { "name": name, "namespace": "billing", "uid": format!("uid-{name}") },
        "spec": { "backend": { "s3": { "bucket": name } },
                  "encryption": { "passwordSecretRef": { "name": "pw" } } },
        "status": { "phase": "Ready" },
    })
}

fn restore(source: Value) -> Value {
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "billing", "uid": "uid-r" },
        "spec": { "repository": { "name": "nas" }, "source": source,
                  "target": { "pvcRef": { "name": "data" } },
                  "mover": { "inheritSecurityContextFrom": { "snapshot": {} } } },
    })
}

/// A fan-out over direct storage: the newest row is in the OTHER repository.
#[tokio::test]
async fn a_fan_out_restore_pins_from_the_selected_repository() {
    let mut fan_out = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    fan_out.spec.repository = None;
    fan_out.spec.repositories = ["nas", "offsite"]
        .map(|name| serde_json::from_value(json!({ "name": name })).unwrap())
        .to_vec();
    let [ours, ..] = ways_to_name("nas");
    let [theirs, ..] = ways_to_name("offsite");
    for source in [
        json!({ "fromPolicy": { "name": "pg" } }),
        json!({ "identity": { "username": "pg", "hostname": "billing",
                              "sourcePath": "/pvc/data" } }),
    ] {
        let (ctx, _) = recording_context(vec![
            ("snapshotpolicies", serde_json::to_value(&fan_out).unwrap()),
            ("repositories", repository("nas")),
            ("repositories", repository("offsite")),
            ("snapshots", row("in-nas", 1, ours.clone())),
            ("snapshots", row("in-offsite", 2, theirs.clone())),
        ]);
        let restore: Restore = serde_json::from_value(restore(source.clone())).unwrap();
        let target = kopiur_api::snapshot::PvcTargetRef {
            namespace: "billing".into(),
            name: "data".into(),
        };
        let resolution = resolve_snapshot(
            &ctx,
            &restore,
            "billing",
            0,
            Some(&target),
            &mut PassCache::default(),
        )
        .await
        .unwrap();
        let SourceResolution::Resolved(Some(ResolveOutcome::Pinned(row))) = resolution else {
            panic!("{source}: not pinned");
        };
        assert_eq!(row.kopia_snapshot_id, "in-nas", "{source}");
        let meta = snapshot_recorded_source(
            &ctx,
            &restore,
            "billing",
            Some(&row.kopia_snapshot_id),
            Some(&target),
        )
        .await
        .unwrap()
        .expect("inherits");
        assert_eq!(meta.snapshot, "billing/in-nas", "{source}");
    }
}

/// The policy changed after the restore was pinned, and no longer says which path
/// this volume has. The launch used to retry with only an Event.
#[tokio::test]
async fn a_lookup_that_fails_after_the_pin_is_a_condition() {
    let selector = |app: &str| {
        json!({ "pvcSelector": { "labelSelector": { "matchLabels": { "app": app } } },
                "sourcePathOverride": "/shared" })
    };
    let policy = policy("pg", json!([selector("a"), selector("b")]));
    let mut object = restore(json!({ "fromPolicy": { "name": "pg" } }));
    object["status"] = json!({ "phase": "Resolving", "resolved": {
        "resolution": "Snapshot", "kopiaSnapshotID": "k1" } });
    let (ctx, writes) = recording_context(vec![
        ("snapshotpolicies", serde_json::to_value(&policy).unwrap()),
        ("repositories", repository("nas")),
        ("restores", object.clone()),
        (
            "persistentvolumeclaims",
            json!({ "apiVersion": "v1", "kind": "PersistentVolumeClaim",
                    "metadata": { "name": "data", "namespace": "billing" },
                    "spec": {}, "status": { "phase": "Bound" } }),
        ),
        (
            "serviceaccounts",
            json!({ "apiVersion": "v1", "kind": "ServiceAccount",
                    "metadata": { "name": "kopiur-mover", "namespace": "billing" } }),
        ),
    ]);
    let restore = std::sync::Arc::new(serde_json::from_value(object).unwrap());
    let err = reconcile(restore, std::sync::Arc::new(ctx))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::MissingRecordedIdentity(_)), "{err:?}");
    let (status, reason, message) =
        written_condition(&writes, SECURITY_CONTEXT_INHERITED_CONDITION).expect("a condition");
    assert_eq!(
        (status.as_str(), reason.as_str()),
        ("False", MISSING_RECORDED_IDENTITY_REASON)
    );
    assert!(message.contains("sourcePath"), "{message}");
}
