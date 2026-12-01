use super::*;

// --- policy-deletion cascade (spec.deletion.onPolicyDelete) --------------

#[test]
fn policy_deletion_on_policy_delete_schema_default_is_retain() {
    // Mirrors snapshot_schedule's schedule_deletion_on_schedule_delete_schema_default_is_retain:
    // context-free default, safe to server-side-materialize because
    // effective_on_policy_delete maps an absent sub-object to the same value.
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    assert_eq!(
        spec["properties"]["deletion"]["properties"]["onPolicyDelete"]["default"],
        serde_json::json!("Retain")
    );
    assert_eq!(
        effective_on_policy_delete(None),
        crate::common::PolicyDeletePolicy::Retain
    );
}

#[test]
fn policy_deletion_round_trips_and_absent_stays_none() {
    use crate::common::PolicyDeletePolicy;

    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: d } } ]\n\
             deletion: { onPolicyDelete: Delete }\n",
    );
    assert_eq!(
        spec.deletion.as_ref().map(|d| d.on_policy_delete),
        Some(PolicyDeletePolicy::Delete)
    );
    assert_eq!(
        effective_on_policy_delete(spec.deletion.as_ref()),
        PolicyDeletePolicy::Delete
    );
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["deletion"]["onPolicyDelete"], "Delete");
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec, reparsed);

    // Absent sub-object stays None (not materialized to Retain client-side).
    let bare: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert!(bare.deletion.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("deletion")
            .is_none(),
        "absent deletion must be elided"
    );
    assert_eq!(
        effective_on_policy_delete(bare.deletion.as_ref()),
        PolicyDeletePolicy::Retain
    );
}

#[test]
fn policy_deletion_unknown_on_policy_delete_value_is_rejected() {
    let value: serde_json::Value =
        serde_saphyr::from_str("deletion:\n  onPolicyDelete: Orphan\n").unwrap();
    assert!(serde_json::from_value::<SnapshotPolicySpec>(value).is_err());
}

#[test]
fn policy_delete_policy_serializes_to_expected_strings() {
    use crate::common::PolicyDeletePolicy;

    assert_eq!(
        serde_json::to_value(PolicyDeletePolicy::Retain).unwrap(),
        "Retain"
    );
    assert_eq!(
        serde_json::to_value(PolicyDeletePolicy::Delete).unwrap(),
        "Delete"
    );
    assert_eq!(PolicyDeletePolicy::default(), PolicyDeletePolicy::Retain);
}

// --- adoption (spec.adoption + status.adoption) --------------------------

#[test]
fn policy_adoption_round_trips_and_absent_stays_none() {
    use crate::common::SnapshotAdoption;

    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: d } } ]\n\
             adoption: Ignore\n",
    );
    assert_eq!(spec.adoption, Some(SnapshotAdoption::Ignore));
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["adoption"], "Ignore");
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec, reparsed);

    let bare: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert!(bare.adoption.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("adoption")
            .is_none(),
        "absent adoption must be elided"
    );
}

#[test]
fn policy_adoption_schema_carries_no_default() {
    // §4a: the effective default (`Adopt`) is context-dependent (a policy ->
    // repo -> constant inheritance chain), so no schemars `default` is
    // emitted for THIS field — the reference stays `—`.
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let prop = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["adoption"];
    assert!(
        prop.get("default").is_none(),
        "spec.adoption must NOT carry a schema default: {prop}"
    );
    assert_eq!(prop["enum"].as_array().map(|a| a.len()), Some(2), "{prop}");
}
