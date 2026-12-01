use super::*;

#[test]
fn cluster_repository_crd_metadata_is_correct() {
    // `crd()` exercises schema generation; mis-encoded enums panic here.
    let crd = ClusterRepository::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "ClusterRepository");
    // Cluster-scoped: this is the load-bearing assertion vs. namespaced CRDs.
    assert_eq!(crd.spec.scope, "Cluster");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

#[test]
fn cluster_repository_roundtrip_matches_adr_shape() {
    // Mirrors ADR-0001 §3.2 / §5.2.
    let yaml = r#"
backend:
  s3:
    bucket: org-kopia-repo
    prefix: ""
    endpoint: s3.us-east-1.amazonaws.com
    region: us-east-1
    auth:
      secretRef:
        name: kopia-platform-creds
        namespace: kopia-system
encryption:
  passwordSecretRef:
    name: kopia-platform-creds
    namespace: kopia-system
    key: KOPIA_PASSWORD
create:
  enabled: true
  encryption: AES256-GCM-HMAC-SHA256
allowedNamespaces:
  list: [production, staging, billing]
identityDefaults:
  hostnameExpr: "namespace"
  usernameExpr: "namespace + '-' + policyName"
catalog:
  retain:
    perIdentity: 50
    maxAgeDays: 60
  refreshInterval: 5m
  fallbackNamespace: kopia-system
"#;
    let spec: ClusterRepositorySpec = from_yaml(yaml);
    match &spec.backend {
        Backend::S3(s3) => assert_eq!(s3.bucket, "org-kopia-repo"),
        other => panic!("expected S3 backend, got {}", other.kind_str()),
    }
    match &spec.allowed_namespaces {
        AllowedNamespaces::List(ns) => {
            assert_eq!(ns, &["production", "staging", "billing"]);
        }
        other => panic!("expected List, got {}", other.kind_str()),
    }
    let id = spec.identity_defaults.as_ref().expect("identityDefaults");
    assert_eq!(id.hostname_expr.as_deref(), Some("namespace"));
    assert_eq!(
        id.username_expr.as_deref(),
        Some("namespace + '-' + policyName")
    );
    assert_eq!(
        spec.catalog.as_ref().unwrap().fallback_namespace.as_deref(),
        Some("kopia-system")
    );

    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn allowed_namespaces_selector_variant() {
    let v: AllowedNamespaces =
        from_yaml("selector:\n  matchLabels: { kopiur.home-operations.com/tier: enterprise }\n");
    assert_eq!(v.kind_str(), "Selector");
    let json = serde_json::to_value(&v).unwrap();
    assert_eq!(
        json["selector"]["matchLabels"]["kopiur.home-operations.com/tier"],
        "enterprise"
    );
}

#[test]
fn allowed_namespaces_all_variant() {
    let v: AllowedNamespaces = from_yaml("all: true\n");
    assert_eq!(v.kind_str(), "All");
    assert_eq!(serde_json::to_value(&v).unwrap()["all"], true);
}

#[test]
fn allowed_namespaces_unknown_variant_is_rejected() {
    let value: serde_json::Value = serde_saphyr::from_str("everyone: true\n").unwrap();
    assert!(serde_json::from_value::<AllowedNamespaces>(value).is_err());
}
