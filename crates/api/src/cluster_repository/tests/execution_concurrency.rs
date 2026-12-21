use super::*;

#[test]
fn execution_round_trips_and_is_absent_by_default() {
    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
                    allowedNamespaces: { all: true }\n";

    // Absent: nothing is serialized, so existing manifests are unchanged.
    let absent: ClusterRepositorySpec = from_yaml(head);
    assert_eq!(absent.execution, None);
    assert!(
        serde_json::to_value(&absent)
            .expect("serialize")
            .get("execution")
            .is_none()
    );

    let spec: ClusterRepositorySpec = from_yaml(&format!("{head}execution:\n  mode: Central\n"));
    assert_eq!(
        spec.execution,
        Some(ExecutionSpec {
            mode: ExecutionMode::Central
        })
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["execution"], serde_json::json!({ "mode": "Central" }));
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    let explicit: ClusterRepositorySpec =
        from_yaml(&format!("{head}execution:\n  mode: InNamespace\n"));
    assert_eq!(
        explicit.execution.map(|e| e.mode),
        Some(ExecutionMode::InNamespace)
    );
}

#[test]
fn execution_rejects_an_unknown_mode_and_an_empty_block() {
    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
                    allowedNamespaces: { all: true }\n";
    for bad in ["execution:\n  mode: Remote\n", "execution: {}\n"] {
        let v: serde_json::Value = serde_saphyr::from_str(&format!("{head}{bad}")).expect("yaml");
        assert!(
            serde_json::from_value::<ClusterRepositorySpec>(v).is_err(),
            "`{bad}` must not deserialize"
        );
    }
}

#[test]
fn execution_mode_is_a_closed_enum_in_the_schema() {
    let json = serde_json::to_value(ClusterRepository::crd()).unwrap();
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    let execution = &spec["properties"]["execution"];
    assert_eq!(
        execution["properties"]["mode"]["enum"],
        serde_json::json!(["InNamespace", "Central"])
    );
    assert_eq!(execution["required"], serde_json::json!(["mode"]));
}

#[test]
fn concurrency_round_trips_on_cluster_repository() {
    use crate::common::ConcurrencySpec;
    use crate::consts::effective_max_concurrent_jobs;

    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
                    allowedNamespaces: { all: true }\n";

    let spec: ClusterRepositorySpec =
        from_yaml(&format!("{head}concurrency:\n  maxConcurrentJobs: 4\n"));
    assert_eq!(
        spec.concurrency,
        Some(ConcurrencySpec {
            max_concurrent_jobs: Some(4),
            max_concurrent_delete_jobs: None,
            max_concurrent_verify_jobs: None,
        })
    );
    assert_eq!(
        effective_max_concurrent_jobs(spec.concurrency.as_ref()).map(|n| n.get()),
        Some(4)
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["concurrency"]["maxConcurrentJobs"], 4);
    let reparsed: ClusterRepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // `0` is the explicit "unlimited" spelling; it round-trips as itself
    // rather than being normalized away, and resolves to uncapped.
    let zero: ClusterRepositorySpec =
        from_yaml(&format!("{head}concurrency:\n  maxConcurrentJobs: 0\n"));
    assert_eq!(
        zero.concurrency.and_then(|c| c.max_concurrent_jobs),
        Some(0)
    );
    assert_eq!(
        effective_max_concurrent_jobs(zero.concurrency.as_ref()),
        None
    );

    // Absent stays None and is elided (no stored-object churn).
    let bare: ClusterRepositorySpec = from_yaml(head);
    assert!(bare.concurrency.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("concurrency")
            .is_none(),
        "absent concurrency must be elided"
    );
}
