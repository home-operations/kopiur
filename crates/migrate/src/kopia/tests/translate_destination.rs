use super::*;

// --- translate_destination ---

#[test]
fn destination_source_identity_maps_to_identity_restore() {
    let spec = dest_spec(serde_json::json!({
        "trigger": { "manual": "once" },
        "kopia": {
            "repository": "vs-secret",
            "destinationPVC": "data",
            "sourceIdentity": {
                "sourceName": "web.app",
                "sourceNamespace": "prod_ns",
                "sourcePVCName": "web-data"
            },
            "restoreAsOf": "2026-06-01T00:00:00Z",
            "previous": 1,
            "enableFileDeletion": true,
            "cacheCapacity": "1Gi",
            "shallow": 5
        }
    }));
    let t = translate_destination("app-dst", "media", &spec, &repo_ref(), "unused").unwrap();
    let restore = &t.objects[0];
    assert_eq!(restore["kind"], "Restore");
    // Raw-identity restores REQUIRE spec.repository.
    assert_eq!(restore["spec"]["repository"]["name"], "adopted");
    // Fork sanitization applies to the derived identity.
    assert_eq!(restore["spec"]["source"]["identity"]["username"], "webapp");
    assert_eq!(restore["spec"]["source"]["identity"]["hostname"], "prod-ns");
    assert_eq!(restore["spec"]["source"]["identity"]["sourcePath"], "/data");
    assert_eq!(
        restore["spec"]["source"]["identity"]["asOf"],
        "2026-06-01T00:00:00Z"
    );
    assert_eq!(restore["spec"]["source"]["identity"]["offset"], 1);
    assert_eq!(restore["spec"]["target"]["pvcRef"]["name"], "data");
    assert_eq!(restore["spec"]["options"]["enableFileDeletion"], true);
    assert_eq!(restore["spec"]["mover"]["cache"]["capacity"], "1Gi");
    // Identity restores keep the fail-closed onMissingSnapshot default.
    assert!(restore["spec"].get("policy").is_none());
    // shallow has no kopiur equivalent.
    assert!(t.notes.iter().any(|n| n.field == "spec.kopia.shallow"
        && matches!(n.disposition, Disposition::Unmappable { .. })));

    // Real type round-trip, with an exhaustive match on the source form
    // (type-safety thesis: a new RestoreSource variant must be decided here).
    let typed: kopiur_api::RestoreSpec =
        serde_json::from_value(restore["spec"].clone()).expect("valid RestoreSpec");
    match typed.source {
        kopiur_api::restore::RestoreSource::Identity(id) => {
            assert_eq!(id.username, "webapp");
            assert_eq!(id.hostname, "prod-ns");
            assert_eq!(id.source_path.as_deref(), Some("/data"));
            assert_eq!(id.offset, Some(1));
        }
        kopiur_api::restore::RestoreSource::SnapshotRef(_)
        | kopiur_api::restore::RestoreSource::FromPolicy(_) => {
            panic!("sourceIdentity must produce an identity source")
        }
    }
}

#[test]
fn destination_explicit_identity_pair_is_verbatim() {
    let spec = dest_spec(serde_json::json!({
        "kopia": {
            "repository": "vs-secret",
            "destinationPVC": "data",
            "username": "Custom_User",
            "hostname": "custom.host"
        }
    }));
    let t = translate_destination("dst", "media", &spec, &repo_ref(), "unused").unwrap();
    let restore = &t.objects[0];
    assert_eq!(
        restore["spec"]["source"]["identity"]["username"],
        "Custom_User"
    );
    assert_eq!(
        restore["spec"]["source"]["identity"]["hostname"],
        "custom.host"
    );
    assert_eq!(restore["spec"]["source"]["identity"]["sourcePath"], "/data");
}

#[test]
fn destination_pvc_precedence_accounts_for_dropped_provisioning_knobs() {
    // destinationPVC wins over capacity/accessModes/storageClassName —
    // the losers must land in the accounting, not vanish.
    let spec = dest_spec(serde_json::json!({
        "kopia": {
            "repository": "vs-secret",
            "destinationPVC": "data",
            "capacity": "10Gi",
            "storageClassName": "fast",
            "username": "u",
            "hostname": "h"
        }
    }));
    let t = translate_destination("dst", "media", &spec, &repo_ref(), "unused").unwrap();
    for field in ["spec.kopia.capacity", "spec.kopia.storageClassName"] {
        assert!(
            t.notes
                .iter()
                .any(|n| n.field == field && matches!(&n.disposition, Disposition::Ignored { .. })),
            "missing ignored note for {field}: {:?}",
            t.notes
        );
    }
}

#[test]
fn destination_without_identity_falls_back_to_from_policy() {
    let spec = dest_spec(serde_json::json!({
        "kopia": {
            "repository": "vs-secret",
            "capacity": "10Gi",
            "restoreAsOf": "2026-06-01T00:00:00Z"
        }
    }));
    let t = translate_destination("dst", "media", &spec, &repo_ref(), "app").unwrap();
    let restore = &t.objects[0];
    assert_eq!(restore["spec"]["source"]["fromPolicy"]["name"], "app");
    assert_eq!(
        restore["spec"]["source"]["fromPolicy"]["asOf"],
        "2026-06-01T00:00:00Z"
    );
    assert_eq!(restore["spec"]["policy"]["onMissingSnapshot"], "Continue");
    assert_eq!(restore["spec"]["target"]["pvc"]["capacity"], "10Gi");
    let _typed: kopiur_api::RestoreSpec =
        serde_json::from_value(restore["spec"].clone()).expect("valid RestoreSpec");
}

#[test]
fn destination_partial_identity_pair_is_unmappable_and_falls_back() {
    let spec = dest_spec(serde_json::json!({
        "kopia": {
            "repository": "vs-secret",
            "destinationPVC": "data",
            "username": "only-user"
        }
    }));
    let t = translate_destination("dst", "media", &spec, &repo_ref(), "app").unwrap();
    assert!(t.has_unmappable);
    let restore = &t.objects[0];
    assert_eq!(restore["spec"]["source"]["fromPolicy"]["name"], "app");
}
