use super::*;
use kopiur_api::testutil::from_yaml;

#[test]
fn the_report_serializes_to_the_shape_the_cli_prints() {
    let repo: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
status:
  phase: Ready
  backend: Filesystem
"#,
    );
    let inputs = StatusInputs {
        repositories: vec![repo],
        cluster_repositories: Vec::new(),
        policies: Vec::new(),
        schedules: Vec::new(),
        snapshot_replications: Some(Vec::new()),
        maintenances: Some(Vec::new()),
        snapshots: Vec::new(),
        restores: Vec::new(),
        notes: Vec::new(),
    };
    let value = serde_json::to_value(build_report(&inputs, None)).unwrap();
    assert_eq!(
        value["repositories"][0]["name"], "nas",
        "the wire body is the ops report itself: {value}"
    );
    assert_eq!(value["repositories"][0]["phase"], "Ready");
    assert!(
        value.get("inFlight").is_some(),
        "the report's own camelCase keys travel untouched: {value}"
    );
}

#[test]
fn owned_copies_out_of_the_shared_cache() {
    let repo: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
"#,
    );
    let shared = vec![std::sync::Arc::new(repo)];
    let copied = owned(shared.clone());
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0].metadata.name.as_deref(), Some("nas"));
    assert_eq!(
        std::sync::Arc::strong_count(&shared[0]),
        1,
        "copying out must not leave the cache's object borrowed"
    );
}

#[test]
fn a_forbidden_optional_kind_is_omitted_with_a_note() {
    let forbidden = kopiur_ops::OpsError::Forbidden {
        verb: "list",
        resource: "maintenances",
        scope: String::new(),
        source: Box::new(kube::Error::Api(
            kube::core::Status::failure("denied", "Forbidden")
                .with_code(403)
                .boxed(),
        )),
    };
    let mut notes = Vec::new();
    let got = forbidden_as_absent::<Maintenance>(Err(forbidden), "maintenances", &mut notes)
        .expect("403 must not fail the overview");
    assert!(got.is_none());
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("maintenances"), "{notes:?}");
    // Any other error stays fatal.
    let other = kopiur_ops::OpsError::KindNotInstalled {
        kind: "Maintenance",
        source: Box::new(kube::Error::Api(
            kube::core::Status::failure("gone", "NotFound")
                .with_code(404)
                .boxed(),
        )),
    };
    assert!(forbidden_as_absent::<Maintenance>(Err(other), "maintenances", &mut notes).is_err());
}
