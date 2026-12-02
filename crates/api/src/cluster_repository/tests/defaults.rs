use super::*;

#[test]
fn schedule_defaults_timezone_round_trips() {
    let yaml = r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }
allowedNamespaces: { all: true }
scheduleDefaults:
  timezone: America/New_York
"#;
    let spec: ClusterRepositorySpec = from_yaml(yaml);
    assert_eq!(
        spec.schedule_defaults
            .as_ref()
            .and_then(|d| d.timezone.as_deref()),
        Some("America/New_York")
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["scheduleDefaults"]["timezone"], "America/New_York");
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent scheduleDefaults stays None and is elided (no stored-object churn).
    let bare: ClusterRepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
             allowedNamespaces: { all: true }\n",
    );
    assert!(bare.schedule_defaults.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("scheduleDefaults")
            .is_none(),
        "absent scheduleDefaults must be elided"
    );
}

#[test]
fn identity_defaults_cluster_round_trips() {
    // `identityDefaults.cluster` is the multi-cluster shared-repo identity
    // suffix (M1): present, it round-trips through serde like any other field.
    let yaml = r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }
allowedNamespaces: { all: true }
identityDefaults:
  cluster: east
"#;
    let spec: ClusterRepositorySpec = from_yaml(yaml);
    let id = spec.identity_defaults.as_ref().expect("identityDefaults");
    assert_eq!(id.cluster.as_deref(), Some("east"));
    assert!(id.hostname_expr.is_none());
    assert!(id.username_expr.is_none());

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["identityDefaults"]["cluster"], "east");
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent `cluster` stays None and is elided (no stored-object churn) —
    // exercised independently of the existing `identityDefaults` back-compat
    // fixture in `cluster_repository_roundtrip_matches_adr_shape`, which is
    // left untouched.
    let bare: ClusterRepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
             allowedNamespaces: { all: true }\n\
             identityDefaults:\n  hostnameExpr: namespace\n",
    );
    let id = bare.identity_defaults.as_ref().expect("identityDefaults");
    assert!(id.cluster.is_none());
    assert!(
        serde_json::to_value(&bare).unwrap()["identityDefaults"]
            .get("cluster")
            .is_none(),
        "absent identityDefaults.cluster must be elided"
    );
}

#[test]
fn deletion_protection_threshold_schema_default_matches_the_constant() {
    let crd = ClusterRepository::crd();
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
fn health_probe_schema_defaults_mirror_the_repository_twin() {
    // #345: the ClusterRepository CRD must carry the same context-free
    // probe defaults as the namespaced Repository — default-ON and the
    // breaker (`Degrade`) as the onFailure default. The resolvers
    // (`RepositoryHealthProbeSpec::enabled` / `effective_on_failure`) are
    // shared, so only the schema emission needs its own guard here.
    let crd = ClusterRepository::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let probe = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["health"]["properties"]["probe"]["properties"];
    assert_eq!(
        probe["enabled"]["default"],
        serde_json::json!(crate::consts::DEFAULT_HEALTH_PROBE_ENABLED)
    );
    assert_eq!(probe["onFailure"]["default"], serde_json::json!("Degrade"));
    assert_eq!(probe["interval"]["default"], serde_json::json!("30m"));
    assert_eq!(probe["failureThreshold"]["default"], serde_json::json!(3));
}

#[test]
fn deletion_protection_round_trips_on_cluster_repository() {
    let yaml = r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }
allowedNamespaces: { all: true }
deletionProtection:
  threshold: 0
"#;
    let spec: ClusterRepositorySpec = from_yaml(yaml);
    assert_eq!(
        spec.deletion_protection.as_ref().and_then(|d| d.threshold),
        Some(0)
    );
    assert_eq!(
        crate::consts::effective_mass_deletion_threshold(spec.deletion_protection.as_ref()),
        0,
        "Some(0) must pass through as the disable sentinel"
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["deletionProtection"]["threshold"], 0);
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent stays None and is elided.
    let bare: ClusterRepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
             allowedNamespaces: { all: true }\n",
    );
    assert!(bare.deletion_protection.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("deletionProtection")
            .is_none(),
        "absent deletionProtection must be elided"
    );
}

#[test]
fn concurrency_max_concurrent_jobs_emits_no_schema_default() {
    // The `ClusterRepository` mirror of the `Repository` guard. Both kinds
    // embed the SAME `ConcurrencySpec`, but each generates its own CRD schema,
    // so a schemars `default` added to the shared struct would materialize on
    // both — and a guard that only watched one kind would let it through on the
    // other. §4a: absent ≡ 0 ≡ unlimited, so a server-side default would stamp
    // `{maxConcurrentJobs: 0}` onto every stored cluster repository for no
    // behavior change at all.
    let json = serde_json::to_value(ClusterRepository::crd()).unwrap();
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    let field = &spec["properties"]["concurrency"]["properties"]["maxConcurrentJobs"];
    assert!(
        !field.is_null(),
        "the field itself must exist in the schema: {spec}"
    );
    assert!(
        field.get("default").is_none(),
        "maxConcurrentJobs must NOT carry a schema default: {field}"
    );
    assert_eq!(crate::consts::effective_max_concurrent_jobs(None), None);
}

#[test]
fn schedule_defaults_jitter_round_trips_on_cluster_repository() {
    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
                    allowedNamespaces: { all: true }\n";
    let spec: ClusterRepositorySpec = from_yaml(&format!(
        "{head}scheduleDefaults:\n  timezone: America/New_York\n  jitter: 10m\n"
    ));
    let sd = spec.schedule_defaults.as_ref().expect("scheduleDefaults");
    assert_eq!(sd.jitter.as_deref(), Some("10m"));
    assert_eq!(sd.timezone.as_deref(), Some("America/New_York"));
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["scheduleDefaults"]["jitter"], "10m");
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // A scheduleDefaults with only a timezone elides jitter entirely.
    let tz_only: ClusterRepositorySpec = from_yaml(&format!(
        "{head}scheduleDefaults:\n  timezone: America/New_York\n"
    ));
    assert!(
        tz_only
            .schedule_defaults
            .as_ref()
            .and_then(|d| d.jitter.as_ref())
            .is_none()
    );
    assert!(
        serde_json::to_value(&tz_only).unwrap()["scheduleDefaults"]
            .get("jitter")
            .is_none(),
        "absent jitter must be elided"
    );
}

#[test]
fn mover_defaults_pod_metadata_round_trips_on_cluster_repository() {
    let spec: ClusterRepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
             allowedNamespaces: { all: true }\n\
             moverDefaults:\n\
             \x20 podLabels: { kueue.x-k8s.io/queue-name: backups }\n\
             \x20 podAnnotations: { sidecar.istio.io/inject: \"false\" }\n",
    );
    let md = spec.mover_defaults.as_ref().expect("moverDefaults");
    assert_eq!(
        md.pod_labels
            .as_ref()
            .and_then(|m| m.get("kueue.x-k8s.io/queue-name"))
            .map(String::as_str),
        Some("backups")
    );
    assert_eq!(
        md.pod_annotations
            .as_ref()
            .and_then(|m| m.get("sidecar.istio.io/inject"))
            .map(String::as_str),
        Some("false")
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}
