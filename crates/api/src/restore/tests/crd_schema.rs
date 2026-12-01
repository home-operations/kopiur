use super::*;

#[test]
fn restore_crd_metadata_is_correct() {
    let crd = Restore::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "Restore");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

#[test]
fn restore_crd_carries_target_xor_x_kubernetes_validation() {
    // §15: the generated CRD spec schema must carry the operator-authored
    // x-kubernetes-validations rule (exactly-one-of target.*) at the spec level,
    // surviving kube's structural-schema rewriter.
    let crd = Restore::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let spec_schema =
        &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    let rules = spec_schema["x-kubernetes-validations"]
        .as_array()
        .expect("spec.x-kubernetes-validations present");
    assert!(
        rules.iter().any(|r| r["rule"]
            .as_str()
            .is_some_and(|s| s.contains("target.populator"))),
        "expected the target XOR rule; got {rules:?}"
    );
}

#[test]
fn from_policy_offset_carries_static_openapi_default_in_crd() {
    // ADR-0005 §1: source.fromPolicy.offset must carry a real schema `default: 0`.
    let crd = Restore::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let default = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["source"]["properties"]["fromPolicy"]["properties"]["offset"]["default"];
    assert_eq!(
        default, 0,
        "fromPolicy.offset must emit `default: 0` in the CRD schema; got {default:?}"
    );
}

#[test]
fn from_policy_offset_defaults_to_zero_when_absent() {
    let spec: RestoreSpec =
        from_yaml("source: { fromPolicy: { name: pg } }\ntarget: { populator: {} }\n");
    match &spec.source {
        RestoreSource::FromPolicy(c) => assert_eq!(c.offset, 0),
        other => panic!("expected FromPolicy, got {}", other.kind_str()),
    }
}

#[test]
fn restore_selection_paths_are_bounded_in_the_crd_schema() {
    // The API server enforces the count/length bounds even with the webhook
    // disabled; they mirror `validate::MAX_SELECTION_PATHS`/`_BYTES`.
    let json = serde_json::to_value(Restore::crd()).expect("serialize CRD");
    let selection = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["properties"]["selection"];
    let paths = &selection["properties"]["paths"];
    assert_eq!(paths["type"], "array", "got {paths}");
    assert_eq!(paths["minItems"], 1);
    assert_eq!(
        paths["maxItems"],
        crate::validate::MAX_SELECTION_PATHS as u64
    );
    assert_eq!(paths["items"]["minLength"], 1);
    assert_eq!(
        paths["items"]["maxLength"],
        crate::validate::MAX_SELECTION_PATH_BYTES as u64
    );
    assert_eq!(selection["required"], serde_json::json!(["paths"]));
}

#[test]
fn restore_pvc_access_modes_render_a_closed_enum_in_the_crd_schema() {
    // The Vec<String> → Vec<PvcAccessMode> migration must surface in the CRD:
    // items are a closed string enum (apiserver rejects typos on new writes),
    // and the legacy-decode `Unknown` variant never appears.
    let crd = Restore::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let items = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["target"]["properties"]["pvc"]["properties"]["accessModes"]["items"];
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
fn restore_legacy_access_mode_decodes_to_unknown_not_an_error() {
    // A pre-enforcement stored Restore with a bogus mode must still
    // deserialize (a serde error would poison the typed watch stream for the
    // whole Kind) — the value lands in `Unknown`, verbatim, and the shared
    // validator rejects it per-CR with the value quoted.
    let spec: RestoreSpec = from_yaml(
        "source: { snapshotRef: { name: b } }\n\
             target: { pvc: { name: restored, capacity: 10Gi, accessModes: [ReadWriteOnze] } }\n",
    );
    match &spec.target {
        RestoreTarget::Pvc(t) => assert_eq!(
            t.access_modes,
            vec![PvcAccessMode::Unknown("ReadWriteOnze".into())]
        ),
        other => panic!("expected Pvc, got {}", other.kind_str()),
    }
    // And it re-serializes unchanged (read-modify-write never mutates it).
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(
        json["target"]["pvc"]["accessModes"],
        serde_json::json!(["ReadWriteOnze"])
    );
}

#[test]
fn restore_crd_schema_carries_the_snapshot_inherit_variant() {
    // `Restore::crd()`/`SnapshotPolicy::crd()` smoke for the new externally-tagged
    // variant: schema generation must not panic, and the Restore schema must
    // surface `inheritSecurityContextFrom.snapshot` as an object property (the
    // SnapshotPolicy schema carries it too — the restriction is webhook-level,
    // not structural).
    let crd = Restore::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let inherit = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["mover"]["properties"]["inheritSecurityContextFrom"]["properties"];
    assert!(
        inherit["snapshot"].is_object(),
        "inheritSecurityContextFrom must carry the `snapshot` variant; got {inherit}"
    );
    assert_eq!(inherit["snapshot"]["type"], "object");
    // The other variants are untouched.
    assert!(inherit["workloadSelector"].is_object());
    assert!(inherit["pvcConsumer"].is_object());
    let _ = crate::SnapshotPolicy::crd();
}

#[test]
fn from_policy_source_path_is_a_bounded_string_in_the_crd_schema() {
    let crd = Restore::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let field = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["source"]["properties"]["fromPolicy"]["properties"]["sourcePath"];
    assert_eq!(field["type"], "string", "got {field}");
    assert_eq!(field["maxLength"], 4096, "got {field}");
}
