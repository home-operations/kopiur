use super::*;

#[test]
fn snapshot_policy_crd_metadata_is_correct() {
    let crd = SnapshotPolicy::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "SnapshotPolicy");
    assert_eq!(crd.spec.names.plural, "snapshotpolicies");
    assert_eq!(
        crd.spec.names.short_names.as_deref(),
        Some(&["kopiasp".to_string()][..])
    );
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

/// The `sources[]` item schema's operator-authored CEL rule, as the API server
/// will see it. Shared by both guards below.
fn source_cel_rule() -> String {
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let source = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["sources"]["items"];
    let rules = source["x-kubernetes-validations"]
        .as_array()
        .expect("sources.items.x-kubernetes-validations present")
        .clone();
    rules
        .iter()
        .find_map(|r| r["rule"].as_str().map(str::to_string))
        .expect("a CEL rule is present on sources.items")
}

#[test]
fn source_schema_carries_exactly_one_of_validation() {
    // §15: the Source sub-object schema carries the exactly-one-of(pvc/
    // pvcSelector/nfs/stream) rule, surviving kube's structural-schema rewriter even
    // as a list-item sub-object.
    let rule = source_cel_rule();
    assert!(rule.contains("pvcSelector") && rule.contains("nfs"));
    assert!(
        rule.contains("== 1"),
        "it must be an exactly-one-of: {rule}"
    );
}

/// The `sources[]` CEL rule must name EVERY [`SourceShape`] variant.
///
/// The mirror of `restore::cel_guard_tests::restore_target_cel_rule_lists_every_variant`,
/// and it exists for the same reason that one does. `source_shape` being an exhaustive
/// enum does NOT keep this rule in step: the rule lives in the generated schema and is
/// enforced by the API SERVER, before the webhook or any reconciler runs. A form added
/// to [`Source`] (hence to [`SourceShape`]) but missing from the rule compiles, passes
/// clippy, passes every other test, and `cargo xtask gen-all` regenerates the CRD with
/// the stale rule intact — `gen-all --check` only detects DRIFT, which a developer
/// clears by regenerating. The first evidence is `kubectl apply` failing in a real
/// cluster with a message naming only the old forms. That is exactly how `streamExec`
/// failed on the Restore side, and this side had no guard at all.
///
/// It also catches the reverse edit: dropping `(has(self.stream) ? 1 : 0)` from a rule
/// this branch TOUCHED — a plausible merge-conflict resolution — makes every stream
/// policy unapplyable cluster-wide, and nothing else here would notice.
///
/// Driving the expectation off `kind_str()` over a one-value-per-variant array means a
/// new variant fails to COMPILE here, with an instruction, rather than in a cluster.
#[test]
fn source_cel_rule_lists_every_variant() {
    let stream = StreamSource {
        file_name: "dump.sql".into(),
        workload_exec: StreamExec {
            pod_selector: Default::default(),
            container: None,
            command: vec!["true".into()],
            timeout: None,
        },
    };
    let pvc = PvcSource {
        name: "data".into(),
    };
    let selector = PvcSelector {
        namespace_selector: None,
        label_selector: None,
    };
    let nfs = NfsVolume {
        server: "nfs.example".into(),
        path: "/export/data".into(),
    };
    // One value per variant, so adding a variant makes this array fail to compile
    // and forces the author to extend it.
    let all = [
        SourceShape::Pvc(&pvc),
        SourceShape::PvcSelector(&selector),
        SourceShape::Nfs(&nfs),
        SourceShape::Stream(&stream),
    ];

    let rule = source_cel_rule();
    for shape in &all {
        // `kind_str` is already the camelCase wire key for this struct.
        let wire = shape.kind_str();
        assert!(
            rule.contains(&format!("has(self.{wire})")),
            "the Source CEL rule does not mention `{wire}`, so the API SERVER will \
                 REJECT that source form before the webhook ever sees it. Add \
                 `(has(self.{wire}) ? 1 : 0)` to the rule (and its message) in \
                 snapshot_policy/source.rs, then re-run `cargo xtask gen-all`.\nrule: {rule}"
        );
    }
}

#[test]
fn snapshot_policy_has_last_snapshot_and_suspended_columns() {
    // ADR-0005 §3: the LAST-SNAPSHOT (status.lastSuccessfulSnapshot) and
    // §14(e) SUSPENDED columns are present in the CRD with the right jsonPaths.
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let cols = json["spec"]["versions"][0]["additionalPrinterColumns"]
        .as_array()
        .expect("printer columns");
    let by_name = |name: &str| {
        cols.iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("missing column {name}"))
    };
    assert_eq!(
        by_name("Last-Snapshot")["jsonPath"],
        ".status.lastSuccessfulSnapshot"
    );
    assert_eq!(by_name("Suspended")["jsonPath"], ".spec.suspend");
}

#[test]
fn snapshot_policy_has_last_verified_column() {
    // ADR-0005 §4: the LAST-VERIFIED (status.lastVerified) column is present.
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let cols = json["spec"]["versions"][0]["additionalPrinterColumns"]
        .as_array()
        .expect("printer columns");
    let col = cols
        .iter()
        .find(|c| c["name"] == "Last-Verified")
        .expect("Last-Verified column");
    assert_eq!(col["jsonPath"], ".status.lastVerified");
}

#[test]
fn snapshot_policy_has_repositories_summary_column() {
    // #368 B1: the REPOSITORIES column renders status.repositorySummary so a
    // multi-repo policy (whose `.spec.repository.name` column is empty) still
    // names its targets in `kubectl get`.
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let cols = json["spec"]["versions"][0]["additionalPrinterColumns"]
        .as_array()
        .expect("printer columns");
    let col = cols
        .iter()
        .find(|c| c["name"] == "Repositories")
        .expect("Repositories column");
    assert_eq!(col["jsonPath"], ".status.repositorySummary");
}

// --- stream source (spec.sources[].stream) -------------------------------

#[test]
fn stream_timeout_schema_default_is_the_shared_constant() {
    // api-conventions §4a: a context-free default, safe to server-side
    // materialize because BOTH resolution sites (the backup Job build and the
    // restore Job build) map an absent/unparseable `timeout` to exactly
    // DEFAULT_STREAM_TIMEOUT_SECS. Asserted on the REAL CRD, and on both CRDs
    // that embed `StreamExec` — a producer and a consumer must not disagree
    // about how long they are allowed to run.
    let policy = serde_json::to_value(SnapshotPolicy::crd()).unwrap();
    let src = &policy["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["sources"]["items"]["properties"]["stream"]["properties"]["workloadExec"]["properties"]["timeout"]
        ["default"];
    assert_eq!(src, &serde_json::json!("1h"));

    let restore = serde_json::to_value(crate::Restore::crd()).unwrap();
    let tgt = &restore["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["target"]["properties"]["streamExec"]["properties"]["workloadExec"]["properties"]["timeout"]
        ["default"];
    assert_eq!(
        tgt, src,
        "the producer and consumer timeout defaults come from one constant"
    );
}

#[test]
fn stream_timeout_schema_default_matches_the_duration_constant() {
    // The schema default is a Go duration STRING but the controller resolves an
    // absent value to a seconds constant. If someone edits one and not the
    // other, the materialized value stops matching the resolver and the
    // default is no longer behavior-preserving — which §4a forbids.
    let rendered = default_stream_timeout().expect("a default is emitted");
    assert_eq!(
        crate::duration::parse_go_duration(&rendered)
            .expect("the emitted default must be a parseable Go duration")
            .as_secs(),
        crate::consts::DEFAULT_STREAM_TIMEOUT_SECS
    );
}

#[test]
fn snapshot_policy_repository_print_column_is_unchanged() {
    // The `Repository` column stays `.spec.repository.name` (renders
    // empty for a multi-repo policy — the `Repositories` summary column
    // covers that shape; documented in docs/src/content/docs/backups.mdx).
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let cols = json["spec"]["versions"][0]["additionalPrinterColumns"]
        .as_array()
        .expect("printer columns");
    let col = cols
        .iter()
        .find(|c| c["name"] == "Repository")
        .expect("Repository column");
    assert_eq!(col["jsonPath"], ".spec.repository.name");
}
