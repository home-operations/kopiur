use super::*;

#[test]
fn restore_passive_populator_mode_uses_explicit_populator_target() {
    // ADR-0005 §9: passive populator mode is now an EXPLICIT `target.populator: {}`
    // (the empty-`target` form is removed). Mirrors ADR-0001 §5.5
    // deploy-or-restore: fromPolicy + Continue + populator.
    let yaml = r#"
source: { fromPolicy: { name: postgres-data, offset: 0 } }
target: { populator: {} }
policy: { onMissingSnapshot: Continue }
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    assert_eq!(spec.source.kind_str(), "FromPolicy");
    assert_eq!(spec.target.kind_str(), "Populator");
    assert!(matches!(spec.target, RestoreTarget::Populator(_)));
    match &spec.source {
        RestoreSource::FromPolicy(c) => {
            assert_eq!(c.name, "postgres-data");
            assert_eq!(c.offset, 0);
        }
        other => panic!("expected FromPolicy, got {}", other.kind_str()),
    }

    // Externally tagged: `{ populator: {} }`.
    let json = serde_json::to_value(&spec).unwrap();
    assert!(json["target"]["populator"].is_object());
    let reparsed: RestoreSpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec, reparsed);
}

#[test]
fn restore_without_target_fails_to_deserialize() {
    // ADR-0005 §9 breaking change: a Restore with no `target` is invalid.
    let value: serde_json::Value =
        serde_saphyr::from_str("source: { snapshotRef: { name: b } }\n").unwrap();
    assert!(
        serde_json::from_value::<RestoreSpec>(value).is_err(),
        "an absent target must be rejected (no empty-target form, ADR-0005 §9)"
    );
}

#[test]
fn restore_populator_rejects_inherit_security_context() {
    // ADR-0005 §9: inheritSecurityContextFrom is meaningless with a populator
    // target (no workload pod exists at provision time) — the validator rejects it.
    use crate::common::{InheritSecurityContextFrom, MoverSpec, PodSelector};
    use crate::validate::validate_restore;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
    let spec = RestoreSpec {
        repository: None,
        source: RestoreSource::FromPolicy(FromPolicy {
            name: "pg".into(),
            namespace: None,
            as_of: None,
            offset: 0,
            source_path: None,
        }),
        target: RestoreTarget::Populator(PopulatorTarget {}),
        options: None,
        selection: None,
        policy: None,
        credential_projection: None,
        mover: Some(MoverSpec {
            inherit_security_context_from: Some(InheritSecurityContextFrom::WorkloadSelector(
                PodSelector {
                    pod_selector: LabelSelector::default(),
                    container: None,
                },
            )),
            ..Default::default()
        }),
        failure_policy: None,
    };
    assert!(matches!(
        validate_restore(&spec),
        Err(crate::error::ValidationError::InvalidFieldValue { .. })
    ));

    // The same populator target WITHOUT inherit is fine.
    let ok = RestoreSpec {
        mover: None,
        ..spec
    };
    assert!(validate_restore(&ok).is_ok());
}

#[test]
fn restore_identity_source_requires_repository_in_practice() {
    // The `identity` source variant; spec.repository is webhook-required (not type-required).
    let yaml = r#"
repository: { kind: Repository, name: nas-primary, namespace: backups }
source:
  identity:
    username: postgres-data
    hostname: billing
    sourcePath: /data
    snapshotID: k1f1ec0a8
target:
  pvcRef: { name: postgres-data-restored }
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    assert_eq!(spec.source.kind_str(), "Identity");
    assert!(spec.repository.is_some());
    match &spec.source {
        RestoreSource::Identity(i) => {
            assert_eq!(i.username, "postgres-data");
            assert_eq!(i.snapshot_id.as_deref(), Some("k1f1ec0a8"));
        }
        other => panic!("expected Identity, got {}", other.kind_str()),
    }
    assert_eq!(spec.target.kind_str(), "PvcRef");

    let json = serde_json::to_value(&spec).unwrap();
    let reparsed: RestoreSpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec, reparsed);
}

#[test]
fn restore_snapshot_inherit_mover_roundtrip() {
    // The restore-only recorded-identity inherit mode, parsed the cluster's way.
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};
    let yaml = r#"
source: { snapshotRef: { name: app-data-backup } }
target: { pvcRef: { name: app-data-restored } }
mover:
  inheritSecurityContextFrom:
    snapshot: {}
"#;
    let spec: RestoreSpec = from_yaml(yaml);
    assert!(matches!(
        spec.mover
            .as_ref()
            .and_then(|m| m.inherit_security_context_from.as_ref()),
        Some(InheritSecurityContextFrom::Snapshot(SnapshotInherit {})),
    ));
    let json = serde_json::to_value(&spec).expect("serialize");
    assert!(json["mover"]["inheritSecurityContextFrom"]["snapshot"].is_object());
    let reparsed: RestoreSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn restore_source_unknown_variant_is_rejected() {
    let value: serde_json::Value = serde_saphyr::from_str("snapshotUrl:\n  url: x\n").unwrap();
    assert!(serde_json::from_value::<RestoreSource>(value).is_err());
}

#[test]
fn from_policy_round_trips_with_and_without_source_path() {
    let with: RestoreSpec = from_yaml(
        "source: { fromPolicy: { name: pg, sourcePath: /pvc/pgdata } }\n\
             target: { populator: {} }\n",
    );
    match &with.source {
        RestoreSource::FromPolicy(c) => {
            assert_eq!(c.source_path.as_deref(), Some("/pvc/pgdata"));
            assert_eq!(c.offset, 0);
        }
        other => panic!("expected FromPolicy, got {}", other.kind_str()),
    }
    let json = serde_json::to_value(&with).expect("serialize");
    assert_eq!(json["source"]["fromPolicy"]["sourcePath"], "/pvc/pgdata");
    let reparsed: RestoreSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(with, reparsed);

    // Absent stays absent on the wire — no new key on an existing object.
    let without: RestoreSpec =
        from_yaml("source: { fromPolicy: { name: pg } }\ntarget: { populator: {} }\n");
    match &without.source {
        RestoreSource::FromPolicy(c) => assert_eq!(c.source_path, None),
        other => panic!("expected FromPolicy, got {}", other.kind_str()),
    }
    let json = serde_json::to_value(&without).expect("serialize");
    assert!(
        json["source"]["fromPolicy"].get("sourcePath").is_none(),
        "{json}"
    );
}
