use super::*;

#[test]
fn repository_phase_all_covers_every_variant_uniquely() {
    // Mirrors the `SnapshotPhase` tripwire: every variant is in ALL with a
    // unique, non-empty label, so the metrics reset set and any consumer
    // iterating phases can never silently miss one.
    let labels: Vec<&str> = RepositoryPhase::ALL.iter().map(|p| p.label()).collect();
    assert_eq!(RepositoryPhase::ALL.len(), 5);
    assert!(labels.iter().all(|l| !l.is_empty()));
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), labels.len(), "phase labels must be unique");
    assert!(RepositoryPhase::ALL.contains(&RepositoryPhase::default()));
}

#[test]
fn repository_schema_emits_context_free_defaults() {
    // brume's complaint: "everything is usually null for the defaults" in the
    // CRD/JSON schema. These context-free constants must surface as a schema
    // `default:` (visible in kubectl explain / the YAML language server, and
    // consumed by the generated field reference). The apiserver materializes
    // them server-side, which is safe ONLY because each field's resolver maps
    // absent → exactly this value (see the paired default fns).
    let crd = Repository::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    assert_eq!(
        spec["properties"]["health"]["properties"]["indexBlobWarnThreshold"]["default"],
        serde_json::json!(1000)
    );
    assert_eq!(
        spec["properties"]["health"]["properties"]["probe"]["properties"]["enabled"]["default"],
        serde_json::json!(crate::consts::DEFAULT_HEALTH_PROBE_ENABLED),
        "the probe must be default-ON in the schema (#345)"
    );
    assert_eq!(
        spec["properties"]["health"]["properties"]["probe"]["properties"]["interval"]["default"],
        serde_json::json!("30m")
    );
    assert_eq!(
        spec["properties"]["health"]["properties"]["probe"]["properties"]["failureThreshold"]["default"],
        serde_json::json!(3)
    );
    assert_eq!(
        spec["properties"]["health"]["properties"]["probe"]["properties"]["onFailure"]["default"],
        serde_json::json!("Degrade"),
        "the breaker (Degrade) must be the schema default for onFailure (#345)"
    );
    assert_eq!(
        spec["properties"]["catalog"]["properties"]["refreshInterval"]["default"],
        serde_json::json!("1h")
    );
    assert_eq!(
        spec["properties"]["server"]["properties"]["service"]["properties"]["port"]["default"],
        serde_json::json!(51515)
    );
}

#[test]
fn health_probe_interval_schema_default_matches_the_duration_constant() {
    // The schema default is a STRING ("30m") but the controller resolves an
    // absent value to the Duration constant. If someone changes the constant
    // without the string (or vice-versa), server-side defaulting would
    // materialize a value that no longer equals the resolver's fallback.
    let s = default_health_probe_interval().expect("some");
    assert_eq!(
        crate::duration::parse_go_duration(&s),
        Some(crate::consts::DEFAULT_HEALTH_PROBE_INTERVAL),
        "default_health_probe_interval() string must parse to DEFAULT_HEALTH_PROBE_INTERVAL"
    );
    assert_eq!(
        default_health_probe_failure_threshold(),
        Some(crate::consts::DEFAULT_HEALTH_PROBE_FAILURE_THRESHOLD)
    );
    assert_eq!(
        default_index_blob_warn_threshold(),
        Some(crate::consts::DEFAULT_INDEX_BLOB_WARN_THRESHOLD)
    );
    assert_eq!(
        default_health_probe_enabled(),
        Some(crate::consts::DEFAULT_HEALTH_PROBE_ENABLED)
    );
    assert_eq!(default_probe_on_failure(), Some(ProbeOnFailure::Degrade));
}

#[test]
fn deletion_protection_threshold_schema_default_matches_the_constant() {
    // Mirrors repository_schema_emits_context_free_defaults: a context-free
    // default is safe to server-side-materialize because
    // effective_mass_deletion_threshold maps absent → this same value.
    let crd = Repository::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    assert_eq!(
        spec["properties"]["deletionProtection"]["properties"]["threshold"]["default"],
        serde_json::json!(crate::consts::DEFAULT_MASS_DELETION_THRESHOLD)
    );
    assert_eq!(
        crate::consts::effective_mass_deletion_threshold(None),
        crate::consts::DEFAULT_MASS_DELETION_THRESHOLD
    );
}

#[test]
fn repository_crd_exposes_index_blobs_print_column() {
    let crd = Repository::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let cols = json["spec"]["versions"][0]["additionalPrinterColumns"]
        .as_array()
        .expect("printer columns present");
    assert!(
        cols.iter()
            .any(|c| c["name"] == "IndexBlobs"
                && c["jsonPath"] == ".status.storageStats.indexBlobCount"),
        "Repository must surface the IndexBlobs print column"
    );
}

#[test]
fn repository_crd_carries_immutability_transition_rules() {
    // §7/§15: the spec schema carries the create.{splitter,hash,encryption,ecc}
    // immutability transition rules — but NOT an `encryption` (password Secret ref)
    // rule: the reference is mutable (kopia fixes only the resolved value, so a
    // rename with identical content must pass).
    let crd = Repository::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let rules = json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["x-kubernetes-validations"]
        .as_array()
        .expect("spec.x-kubernetes-validations present");
    let has = |needle: &str| {
        rules
            .iter()
            .any(|r| r["rule"].as_str().is_some_and(|s| s.contains(needle)))
    };
    assert!(
        !has("self.encryption == oldSelf.encryption"),
        "the password Secret ref must NOT be locked (a rename must be allowed)"
    );
    assert!(has("self.create.splitter == oldSelf.create.splitter"));
    assert!(has("self.create.hash == oldSelf.create.hash"));
    assert!(has("self.create.ecc == oldSelf.create.ecc"));
}

#[test]
fn create_immutability_rules_guard_each_optional_leaf_with_has() {
    // Regression (e2e): a `create.*` immutability rule that dereferences the leaf
    // without a `has()` guard (`self.create.splitter == oldSelf.create.splitter`)
    // raises a CEL "no such key" error whenever `create` is present but the
    // optional leaf is absent — the common `create: {enabled: true}` case. That
    // error fails the WHOLE rule → the apiserver 422s *every* update, so the
    // controller can never add its finalizer or write status and the Repository
    // wedges below Ready. Each `create.*` leaf must therefore be `has()`-guarded.
    let crd = Repository::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let rules = json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["x-kubernetes-validations"]
        .as_array()
        .expect("spec.x-kubernetes-validations present");
    for leaf in ["splitter", "hash", "encryption", "ecc"] {
        let rule = rules
            .iter()
            .find_map(|r| {
                let s = r["rule"].as_str()?;
                s.contains(&format!("self.create.{leaf} == oldSelf.create.{leaf}"))
                    .then_some(s)
            })
            .unwrap_or_else(|| panic!("missing create.{leaf} immutability rule"));
        assert!(
            rule.contains(&format!("has(self.create.{leaf})"))
                && rule.contains(&format!("has(oldSelf.create.{leaf})")),
            "create.{leaf} immutability rule must `has()`-guard the leaf on BOTH sides \
                 (else `create: {{enabled: true}}` 422s every update); got: {rule}"
        );
    }
}

#[test]
fn mode_defaults_to_readwrite_and_emits_openapi_default() {
    // Absent ⇒ ReadWrite (parses) and the schema carries `default: ReadWrite`.
    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\nencryption: { passwordSecretRef: { name: s } }\n",
    );
    assert_eq!(spec.mode, RepositoryMode::ReadWrite);
    assert!(!spec.suspend);
    // Materialized (not skip-elided), so it round-trips into the stored object.
    assert_eq!(serde_json::to_value(&spec).unwrap()["mode"], "ReadWrite");

    let crd = Repository::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let default = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["mode"]["default"];
    assert_eq!(default, "ReadWrite");
}
