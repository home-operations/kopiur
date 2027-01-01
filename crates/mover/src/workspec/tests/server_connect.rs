//! A repository behind a kopia server on the wire, and the operations that refuse one.

use kopiur_api::common::RepositoryMode;
use serde_json::{Value, json};

use super::*;
use crate::serve::ServerWorkSpec;

fn server() -> Value {
    json!({ "kopiaServer": {
        "url": "https://kopia.example.com:51515",
        "trust": { "fingerprint": { "sha256": "ab".repeat(32) } },
        "login": { "username": "kopiur", "hostname": "cluster-a" },
        "snapshotIdentity": "Login",
        "mode": "ReadWrite",
    } })
}

fn storage() -> Value {
    json!({ "filesystem": { "path": "/repo" } })
}

fn spec(operation: Value, repository: Value) -> Value {
    json!({
        "version": 1,
        "operation": operation,
        "identity": { "username": "u", "hostname": "h", "sourcePath": "/data" },
        "repository": repository,
        "targetRef": { "apiVersion": "v1", "kind": "K", "name": "n", "namespace": "ns" },
    })
}

#[test]
fn a_server_round_trips_and_reads_as_a_kopia_login() {
    let wire: RepositoryConnect = serde_json::from_value(server()).unwrap();
    assert_eq!(serde_json::to_value(&wire).unwrap(), server());
    assert_eq!(wire.kind_str(), "KopiaServer");
    let RepositoryConnect::Server(login) = &wire else {
        panic!("{wire:?}")
    };
    assert_eq!(
        login.to_kopia(),
        kopiur_kopia::ServerConnect {
            url: "https://kopia.example.com:51515".into(),
            fingerprint: Some("ab".repeat(32)),
            username: "kopiur".into(),
            hostname: "cluster-a".into(),
        }
    );
    assert_eq!(login.mode(), RepositoryMode::ReadWrite);
}

#[test]
fn a_malformed_server_is_refused_with_its_reason() {
    let error = |edit: fn(&mut Value)| {
        let mut wire = server();
        edit(&mut wire);
        serde_json::from_value::<RepositoryConnect>(wire)
            .unwrap_err()
            .to_string()
    };
    for (edit, reason) in [
        (
            (|w| w["kopiaServer"]["url"] = json!("http://kopia:51515")) as fn(&mut Value),
            "only connect over https",
        ),
        (
            |w| w["kopiaServer"]["trust"] = json!({ "fingerprint": { "sha256": "ab" } }),
            "must be 64 hex digits",
        ),
        (
            |w| w["kopiaServer"]["login"]["username"] = json!("Bob"),
            "not a valid kopia user name part",
        ),
        // Guessing this would misread whose snapshots are whose.
        (
            |w| {
                w["kopiaServer"]
                    .as_object_mut()
                    .unwrap()
                    .remove("snapshotIdentity");
            },
            "missing field `snapshotIdentity`",
        ),
        // Without it a read-only repository would be written: the server does not refuse.
        (
            |w| {
                w["kopiaServer"].as_object_mut().unwrap().remove("mode");
            },
            "missing field `mode`",
        ),
        (
            |w| w["filesystem"] = json!({ "path": "/repo" }),
            "expected map with a single key",
        ),
    ] {
        let got = error(edit);
        assert!(got.contains(reason), "want {reason:?} in {got:?}");
    }
    let unknown = serde_json::from_value::<RepositoryConnect>(json!({ "ftp": {} })).unwrap_err();
    assert!(
        unknown.to_string().contains("unknown variant `ftp`"),
        "{unknown}"
    );
}

/// A repository that has to be storage cannot be written down as a server.
#[test]
fn no_direct_only_field_accepts_a_server() {
    let refs = json!({ "kind": "Repository", "name": "r", "namespace": "n", "uid": "u" });
    let operations = |second: Value| {
        let seed = |from: Value| json!({ "bootstrapRepository": { "seed": { "from": from, "sourceDescription": "d" } } });
        [
            json!({ "replicate": { "destination": second } }),
            json!({ "snapshotReplicate": {
                "destination": second, "destinationRepository": refs, "sourceRepository": refs,
            } }),
            seed(json!({ "backend": second })),
            seed(json!({ "repository": { "kind": "Repository", "name": "s", "connect": second } })),
        ]
    };
    for accepted in operations(storage()) {
        serde_json::from_value::<Operation>(accepted.clone())
            .unwrap_or_else(|e| panic!("{e}: {accepted}"));
    }
    for refused in operations(server()) {
        let err = serde_json::from_value::<Operation>(refused.clone()).unwrap_err();
        assert!(
            err.to_string().contains("unknown variant `kopiaServer`"),
            "{err}: {refused}"
        );
    }

    let serve = |repository: Value| {
        serde_json::from_value::<ServerWorkSpec>(json!({
            "repository": repository, "listenPort": 1, "auth": { "none": {} },
        }))
    };
    assert!(serve(storage()).is_ok());
    assert!(serve(server()).is_err());
}

/// These operations work on the run's own `repository`, whose type also allows a server,
/// so the whole spec is what refuses.
#[test]
fn a_direct_only_operation_on_a_server_does_not_deserialize() {
    let refs = json!({ "kind": "Repository", "name": "r", "namespace": "n", "uid": "u" });
    for operation in [
        json!({ "maintenance": { "mode": "quick", "owner": "o", "takeoverPolicy": "Never" } }),
        json!({ "replicate": { "destination": storage() } }),
        json!({ "snapshotReplicate": {
            "destination": storage(), "destinationRepository": refs, "sourceRepository": refs,
        } }),
    ] {
        serde_json::from_value::<MoverWorkSpec>(spec(operation.clone(), storage()))
            .unwrap_or_else(|e| panic!("{e}: {operation}"));
        let err = serde_json::from_value::<MoverWorkSpec>(spec(operation.clone(), server()))
            .expect_err(&format!("accepted {operation}"))
            .to_string();
        assert!(
            err.contains("needs the repository's storage") && err.contains("Fix: "),
            "{err}"
        );
    }
}

#[test]
fn every_other_operation_runs_against_a_server() {
    for operation in [
        json!({ "snapshot": { "sourcePath": "/data" } }),
        json!({ "restore": { "source": { "snapshot": "k1" }, "targetPath": "/t" } }),
        json!({ "partialRestore": {
            "source": { "snapshot": "k1" }, "targetPath": "/t", "paths": ["a"],
        } }),
        json!({ "snapshotDelete": { "snapshotId": "k1" } }),
        json!({ "snapshotDeleteBatch": { "items": [] } }),
        json!({ "snapshotPin": { "snapshotId": "k1", "pin": true } }),
        json!({ "verify": { "tier": { "quick": {} } } }),
        json!({ "browseSession": {} }),
        json!({ "bootstrapRepository": {} }),
    ] {
        let parsed: MoverWorkSpec = serde_json::from_value(spec(operation.clone(), server()))
            .unwrap_or_else(|e| panic!("{e}: {operation}"));
        assert_eq!(roundtrip(&parsed), parsed);
    }
}

/// Everything admission refuses beside a kopia server, one at a time.
#[test]
fn a_bootstrap_names_the_setting_that_needs_the_storage() {
    let op = |setting: Value| -> BootstrapRepositoryOp { serde_json::from_value(setting).unwrap() };
    let harmless = op(json!({
        "scanCatalog": true, "probeOnly": true, "readOnly": true, "maxReturnedSnapshots": 5,
        "catalogForeignPrefilterCluster": "east", "restampPolicy": "ownFormatsOnly",
        "maintenanceOwnerAliases": ["a@b"], "pinnedUniqueId": "x", "createBlock": "specDisabled",
    }));
    assert_eq!(harmless.storage_setting(), None);
    for (setting, want) in [
        (json!({ "autoCreate": true }), "autoCreate"),
        (json!({ "createViaReinitAck": true }), "createViaReinitAck"),
        (
            json!({ "createOptions": { "splitter": "FIXED" } }),
            "createOptions",
        ),
        (json!({ "maintenanceOwner": "a@b" }), "maintenanceOwner"),
        (
            json!({ "epochParameters": { "minDuration": "1h" } }),
            "epochParameters",
        ),
        (
            json!({ "blobRetention": { "mode": "none" } }),
            "blobRetention",
        ),
        (
            json!({ "seed": { "from": { "backend": storage() }, "sourceDescription": "d" } }),
            "seed",
        ),
    ] {
        assert_eq!(
            op(setting.clone()).storage_setting(),
            Some(want),
            "{setting}"
        );
    }
}
