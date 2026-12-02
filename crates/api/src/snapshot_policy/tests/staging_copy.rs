use super::*;

#[test]
fn copy_method_carries_static_openapi_default_in_crd() {
    // copyMethod must carry a real schema `default: Snapshot` so it appears in
    // `kubectl explain` / the stored object and GitOps stops thrashing. `Snapshot`
    // (crash-consistent CSI staging) is the community-preferred default; `Direct` /
    // `Clone` are opt-in.
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let default = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["copyMethod"]["default"];
    assert_eq!(
        default, "Snapshot",
        "copyMethod must emit `default: Snapshot` in the CRD schema; got {default:?}"
    );
}

#[test]
fn staging_timeout_round_trips_and_defaults_to_absent() {
    // Absent staging parses to None (runtime default 10m applies in the
    // controller) and is skip-elided on the wire.
    let spec: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert_eq!(spec.staging, None);
    let json = serde_json::to_value(&spec).unwrap();
    assert!(
        json.get("staging").is_none(),
        "absent staging must be elided"
    );

    // A set timeout round-trips through the cluster's parse path.
    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: d } } ]\n\
             staging: { timeout: 30m }\n",
    );
    assert_eq!(
        spec.staging,
        Some(StagingSpec {
            timeout: Some("30m".to_string()),
            ..Default::default()
        })
    );
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["staging"]["timeout"], "30m");
}

#[test]
fn staging_overrides_round_trip_and_are_elided_when_absent() {
    // The staged-PVC override pair (storageClassName + accessModes) round-trips
    // through the cluster's parse path; absent fields are skip-elided so
    // "inherit from the source PVC" stays representable as absence.
    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: d } } ]\n\
             staging: { timeout: 30m, storageClassName: cephfs-shallow, accessModes: [ReadOnlyMany] }\n",
    );
    let st = spec.staging.as_ref().unwrap();
    assert_eq!(st.storage_class_name.as_deref(), Some("cephfs-shallow"));
    assert_eq!(st.access_modes, vec![PvcAccessMode::ReadOnlyMany]);
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["staging"]["storageClassName"], "cephfs-shallow");
    assert_eq!(
        json["staging"]["accessModes"],
        serde_json::json!(["ReadOnlyMany"])
    );

    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: d } } ]\n\
             staging: { timeout: 30m }\n",
    );
    let json = serde_json::to_value(&spec).unwrap();
    assert!(json["staging"].get("storageClassName").is_none());
    assert!(json["staging"].get("accessModes").is_none());
}

#[test]
fn staging_access_modes_legacy_value_decodes_to_unknown_not_an_error() {
    // Graceful-decode contract: a non-canonical stored mode deserializes into
    // `Unknown` (rejected later by the shared validator, per-CR) instead of a
    // serde error that would wedge the typed watcher for every SnapshotPolicy.
    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: d } } ]\n\
             staging: { accessModes: [ReadWriteOnze] }\n",
    );
    assert_eq!(
        spec.staging.unwrap().access_modes,
        vec![PvcAccessMode::Unknown("ReadWriteOnze".into())]
    );
}

#[test]
fn staging_access_modes_render_a_closed_enum_in_the_crd_schema() {
    // First `Vec<unit-enum>` in the API crate: pin that the generated CRD
    // schema is `items: {type: string, enum: [...]}` with exactly the four
    // canonical modes — and does NOT leak the legacy-decode `Unknown` variant.
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let items = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["staging"]["properties"]["accessModes"]["items"];
    assert_eq!(
        items["type"], "string",
        "items must be strings; got {items}"
    );
    assert_eq!(
        items["enum"],
        serde_json::json!([
            "ReadWriteOnce",
            "ReadOnlyMany",
            "ReadWriteMany",
            "ReadWriteOncePod"
        ]),
        "items enum must be exactly the canonical modes; got {items}"
    );
}

#[test]
fn copy_method_defaults_to_snapshot_when_absent() {
    // A bare value with a serde default: an omitted copyMethod parses to Snapshot (the
    // crash-consistent CSI-staged behavior).
    let spec: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert_eq!(spec.copy_method, CopyMethod::Snapshot);
    // And it serializes (not skip-elided), so the materialized value round-trips.
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["copyMethod"], "Snapshot");
}
