//! Restore mapping: every source and target body onto the Restore spec.

use super::*;

#[test]
fn restore_body_paths_land_on_spec_selection() {
    // #689: the console's partial restore reaches `spec.selection.paths`
    // verbatim; blank entries are dropped, and none at all is a whole-root
    // restore with no `selection` on the wire.
    let wire = built_spec(serde_json::json!({
        "namespace": "media",
        "source": snapshot_ref_source(),
        "target": pvc_ref_target(),
        "paths": ["docs/report.odt", "  ", "music/album"],
    }));
    assert_eq!(
        wire["spec"]["selection"]["paths"],
        serde_json::json!(["docs/report.odt", "music/album"])
    );
    for paths in [serde_json::json!([]), serde_json::json!(["", " "])] {
        let wire = built_spec(serde_json::json!({
            "namespace": "media",
            "source": snapshot_ref_source(),
            "target": pvc_ref_target(),
            "paths": paths,
        }));
        assert!(wire["spec"].get("selection").is_none(), "{wire}");
    }
}

// --- restore mapping: 3 sources x 2 targets -----------------------------

#[test]
fn a_snapshot_ref_source_maps_to_the_crds_object_ref() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": { "snapshotRef": { "name": "nightly-1", "namespace": "backups" } },
        "target": pvc_ref_target(),
    }));
    assert_eq!(
        spec["spec"]["source"],
        serde_json::json!({ "snapshotRef": { "name": "nightly-1", "namespace": "backups" } })
    );
    assert_eq!(
        spec["spec"]["target"],
        serde_json::json!({ "pvcRef": { "name": "data" } })
    );
    assert_eq!(spec["metadata"]["namespace"], "prod");
}

#[test]
fn a_from_policy_source_carries_as_of_offset_and_the_body_source_path() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": {
            "fromPolicy": {
                "name": "pg",
                "namespace": "db",
                "asOf": "2026-09-01T00:00:00Z",
                "offset": 2,
            }
        },
        "target": pvc_ref_target(),
        "sourcePath": "/pvc/data/sub",
    }));
    assert_eq!(
        spec["spec"]["source"],
        serde_json::json!({
            "fromPolicy": {
                "name": "pg",
                "namespace": "db",
                "asOf": "2026-09-01T00:00:00Z",
                "offset": 2,
                "sourcePath": "/pvc/data/sub",
            }
        })
    );
}

#[test]
fn an_omitted_from_policy_offset_becomes_the_crds_default_of_latest() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": { "fromPolicy": { "name": "pg" } },
        "target": pvc_ref_target(),
    }));
    assert_eq!(
        spec["spec"]["source"]["fromPolicy"]["offset"], 0,
        "0 is the latest snapshot"
    );
    assert!(
        spec["spec"]["source"]["fromPolicy"]
            .get("sourcePath")
            .is_none(),
        "an unset path must not be serialized as null"
    );
}

#[test]
fn an_identity_source_maps_every_component_and_leaves_time_travel_unset() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": {
            "identity": {
                "username": "kopiur",
                "hostname": "nas",
                "sourcePath": "/pvc/data",
                "snapshotId": "k1234",
            }
        },
        "target": pvc_ref_target(),
    }));
    assert_eq!(
        spec["spec"]["source"],
        serde_json::json!({
            "identity": {
                "username": "kopiur",
                "hostname": "nas",
                "sourcePath": "/pvc/data",
                // The CRD renames this to `snapshotID`; a drift here would
                // silently stop pinning the manifest.
                "snapshotID": "k1234",
            }
        })
    );
}

#[test]
fn the_body_source_path_fills_an_identity_that_left_its_own_unset() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": { "identity": { "username": "kopiur", "hostname": "nas" } },
        "target": pvc_ref_target(),
        "sourcePath": "/pvc/data",
    }));
    assert_eq!(
        spec["spec"]["source"]["identity"]["sourcePath"],
        "/pvc/data"
    );
}

#[test]
fn an_identitys_own_source_path_wins_over_the_body_level_one() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": {
            "identity": { "username": "kopiur", "hostname": "nas", "sourcePath": "/specific" }
        },
        "target": pvc_ref_target(),
        "sourcePath": "/general",
    }));
    assert_eq!(
        spec["spec"]["source"]["identity"]["sourcePath"],
        "/specific"
    );
}

#[test]
fn a_source_path_with_a_snapshot_ref_is_refused_rather_than_dropped() {
    // A Snapshot already pins the path it was written from, and there is no
    // field on `snapshotRef` for a second one. Ignoring it would restore the
    // whole snapshot while the caller believed a subtree was restored.
    let body = body_from(serde_json::json!({
        "namespace": "prod",
        "source": snapshot_ref_source(),
        "target": pvc_ref_target(),
        "sourcePath": "/pvc/data/sub",
    }));
    let error = restore_request(&body).expect_err("must be refused");
    assert_eq!(error.status(), Status::BAD_REQUEST);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:invalid-body");
    assert!(
        error.0.what.contains("sourcePath"),
        "the refusal names the field: {}",
        error.0.what
    );
}

#[test]
fn a_created_pvc_target_maps_size_onto_the_crds_capacity() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": snapshot_ref_source(),
        "target": {
            "pvc": { "name": "restored", "storageClassName": "fast", "size": "10Gi" }
        },
    }));
    assert_eq!(
        spec["spec"]["target"],
        serde_json::json!({
            "pvc": {
                "name": "restored",
                "storageClassName": "fast",
                // The wire calls it `size`; the CRD calls it `capacity`.
                "capacity": "10Gi",
            }
        })
    );
}

#[test]
fn a_created_pvc_without_a_storage_class_leaves_the_cluster_default() {
    let spec = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": snapshot_ref_source(),
        "target": { "pvc": { "name": "restored", "size": "1Gi" } },
    }));
    assert_eq!(
        spec["spec"]["target"],
        serde_json::json!({ "pvc": { "name": "restored", "capacity": "1Gi" } })
    );
}

#[test]
fn every_source_and_target_combination_builds_a_restore() {
    let sources = [
        ("snapshotRef", snapshot_ref_source()),
        (
            "fromPolicy",
            serde_json::json!({ "fromPolicy": { "name": "pg" } }),
        ),
        (
            "identity",
            serde_json::json!({ "identity": { "username": "u", "hostname": "h" } }),
        ),
    ];
    let targets = [
        ("pvcRef", pvc_ref_target()),
        (
            "pvc",
            serde_json::json!({ "pvc": { "name": "restored", "size": "1Gi" } }),
        ),
    ];

    for (source_key, source) in &sources {
        for (target_key, target) in &targets {
            let spec = built_spec(serde_json::json!({
                "namespace": "prod",
                "source": source,
                "target": target,
            }));
            assert!(
                spec["spec"]["source"].get(source_key).is_some(),
                "{source_key} x {target_key}: source"
            );
            assert!(
                spec["spec"]["target"].get(target_key).is_some(),
                "{source_key} x {target_key}: target"
            );
            // Nothing the UI does not set may appear on the wire.
            for absent in ["policy", "credentialProjection", "mover", "failurePolicy"] {
                assert!(
                    spec["spec"].get(absent).is_none(),
                    "{source_key} x {target_key}: {absent} must be left to the operator"
                );
            }
        }
    }
}

/// The console used to hard-code "no projection", so a restore whose
/// repository credentials live in another namespace could never be created
/// from it. The choice now reaches `spec.credentialProjection`; unset or
/// `false` writes nothing, leaving the CRD's default (off).
#[test]
fn credential_projection_reaches_the_spec_only_when_asked_for() {
    let base = serde_json::json!({
        "namespace": "prod",
        "source": snapshot_ref_source(),
        "target": pvc_ref_target(),
    });
    let mut on = base.clone();
    on["credentialProjection"] = serde_json::Value::Bool(true);
    assert_eq!(
        built_spec(on)["spec"]["credentialProjection"],
        serde_json::json!({ "enabled": true })
    );

    let mut off = base.clone();
    off["credentialProjection"] = serde_json::Value::Bool(false);
    for value in [base, off] {
        let wire = built_spec(value);
        assert!(wire["spec"].get("credentialProjection").is_none(), "{wire}");
    }
}

#[test]
fn overwrite_maps_to_overwrite_files_alone_and_is_absent_when_unset() {
    let base = serde_json::json!({
        "namespace": "prod",
        "source": snapshot_ref_source(),
        "target": pvc_ref_target(),
    });
    assert!(
        built_spec(base.clone())["spec"].get("options").is_none(),
        "an unset overwrite carries no options at all"
    );

    for wanted in [true, false] {
        let mut value = base.clone();
        value["overwrite"] = serde_json::Value::Bool(wanted);
        assert_eq!(
            built_spec(value)["spec"]["options"],
            serde_json::json!({ "overwriteFiles": wanted }),
            "the directory and symlink knobs keep kopia's defaults"
        );
    }
}

#[test]
fn a_repository_ref_drops_the_namespace_for_a_cluster_repository() {
    let resolved = repository_ref(&RepositoryRefBody {
        kind: "cluster-repository".to_string(),
        name: "nas".to_string(),
        namespace: Some("prod".to_string()),
    })
    .expect("parses");
    assert_eq!(resolved.kind, RepositoryKind::ClusterRepository);
    assert_eq!(resolved.namespace, None);

    let resolved = repository_ref(&RepositoryRefBody {
        kind: "repository".to_string(),
        name: "nas".to_string(),
        namespace: Some("backups".to_string()),
    })
    .expect("parses");
    assert_eq!(resolved.namespace.as_deref(), Some("backups"));
}

#[test]
fn a_named_restore_keeps_its_name_and_an_unnamed_one_is_derived() {
    let named = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": snapshot_ref_source(),
        "target": pvc_ref_target(),
        "name": "my-restore",
    }));
    assert_eq!(named["metadata"]["name"], "my-restore");

    let derived = built_spec(serde_json::json!({
        "namespace": "prod",
        "source": snapshot_ref_source(),
        "target": pvc_ref_target(),
    }));
    assert_eq!(
        derived["metadata"]["name"],
        "restore-nightly-1-20260908120000"
    );
}
