use super::*;

#[test]
fn deletion_protection_round_trips_and_zero_disables() {
    use crate::common::DeletionProtectionSpec;

    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             deletionProtection:\n  threshold: 25\n",
    );
    assert_eq!(
        spec.deletion_protection.as_ref().and_then(|d| d.threshold),
        Some(25)
    );
    assert_eq!(
        crate::consts::effective_mass_deletion_threshold(spec.deletion_protection.as_ref()),
        25
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["deletionProtection"]["threshold"], 25);
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // `Some(0)` is the disable sentinel — it passes through, not "fall back to default".
    let disabled = DeletionProtectionSpec { threshold: Some(0) };
    assert_eq!(
        crate::consts::effective_mass_deletion_threshold(Some(&disabled)),
        0
    );

    // Absent deletionProtection stays None and is elided (no stored-object churn).
    let bare: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n",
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
    // The §4a inverse of `deletion_protection_threshold_schema_default_matches_the_constant`.
    // A schema `default:` is materialized SERVER-SIDE at admission, so emitting
    // one here would stamp `{maxConcurrentJobs: 0}` onto every stored repository
    // — GitOps diff noise for a value that is definitionally identical to the
    // field being absent. Absent ≡ 0 ≡ unlimited, so there is nothing for a
    // default to disambiguate. Pinned so a later "every field should have a
    // default" pass has to read this reasoning first.
    let json = serde_json::to_value(Repository::crd()).unwrap();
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
    // And the resolver agrees that all three spellings mean the same thing.
    assert_eq!(crate::consts::effective_max_concurrent_jobs(None), None);
}

/// #477: delete-batch Jobs are capped per repository. Absent means ONE
/// (single-flight), never unlimited: parallel bulk deletes on one repository
/// only multiply index loads and write contention. No schema `default:`, so
/// stored repositories carry no diff noise, and the resolver owns the 1.
#[test]
fn concurrency_max_concurrent_delete_jobs_defaults_to_one() {
    use crate::common::ConcurrencySpec;
    use crate::consts::effective_max_concurrent_delete_jobs;

    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s } }\n";
    let spec: RepositorySpec = from_yaml(&format!(
        "{head}concurrency:\n  maxConcurrentDeleteJobs: 3\n"
    ));
    assert_eq!(
        spec.concurrency.and_then(|c| c.max_concurrent_delete_jobs),
        Some(3)
    );
    assert_eq!(
        effective_max_concurrent_delete_jobs(spec.concurrency.as_ref()).get(),
        3
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["concurrency"]["maxConcurrentDeleteJobs"], 3);

    assert_eq!(effective_max_concurrent_delete_jobs(None).get(), 1);
    assert_eq!(
        effective_max_concurrent_delete_jobs(Some(&ConcurrencySpec::default())).get(),
        1
    );

    let crd = serde_json::to_value(Repository::crd()).unwrap();
    let field = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["concurrency"]["properties"]["maxConcurrentDeleteJobs"];
    assert!(!field.is_null(), "the field must exist in the schema");
    assert!(field.get("default").is_none(), "no schema default: {field}");
    // The apiserver enforces the floor too, not only the webhook.
    assert_eq!(field["minimum"], 1.0, "{field}");
}

#[test]
fn concurrency_round_trips_and_zero_is_unlimited() {
    use crate::common::ConcurrencySpec;
    use crate::consts::effective_max_concurrent_jobs;

    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s } }\n";

    let spec: RepositorySpec = from_yaml(&format!("{head}concurrency:\n  maxConcurrentJobs: 2\n"));
    assert_eq!(
        spec.concurrency,
        Some(ConcurrencySpec {
            max_concurrent_jobs: Some(2),
            max_concurrent_delete_jobs: None,
            max_concurrent_verify_jobs: None,
        })
    );
    assert_eq!(
        effective_max_concurrent_jobs(spec.concurrency.as_ref()).map(|n| n.get()),
        Some(2)
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["concurrency"]["maxConcurrentJobs"], 2);
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Explicit 0 = unlimited; it survives the round trip as written (nothing
    // normalizes it away) and resolves to uncapped, NOT to a zero-capacity pool.
    let zero: RepositorySpec = from_yaml(&format!("{head}concurrency:\n  maxConcurrentJobs: 0\n"));
    assert_eq!(
        zero.concurrency.and_then(|c| c.max_concurrent_jobs),
        Some(0)
    );
    assert_eq!(
        effective_max_concurrent_jobs(zero.concurrency.as_ref()),
        None
    );

    // An empty `concurrency: {}` block is legal and also means unlimited.
    let empty: RepositorySpec = from_yaml(&format!("{head}concurrency: {{}}\n"));
    assert_eq!(
        empty.concurrency,
        Some(ConcurrencySpec {
            max_concurrent_jobs: None,
            max_concurrent_delete_jobs: None,
            max_concurrent_verify_jobs: None,
        })
    );
    assert_eq!(
        effective_max_concurrent_jobs(empty.concurrency.as_ref()),
        None
    );

    // Absent stays None and is elided.
    let bare: RepositorySpec = from_yaml(head);
    assert!(bare.concurrency.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("concurrency")
            .is_none(),
        "absent concurrency must be elided"
    );
}

/// #892: verify Jobs are capped per repository. Absent means FOUR, `0` means
/// unlimited, and a positive value is the cap verbatim. No schema `default:`,
/// so stored repositories carry no diff noise and the resolver owns the 4.
#[test]
fn concurrency_max_concurrent_verify_jobs_truth_table() {
    use crate::common::ConcurrencySpec;
    use crate::consts::{DEFAULT_MAX_CONCURRENT_VERIFY_JOBS, effective_max_concurrent_verify_jobs};

    let cap = |n: Option<u32>| {
        effective_max_concurrent_verify_jobs(Some(&ConcurrencySpec {
            max_concurrent_verify_jobs: n,
            ..Default::default()
        }))
        .map(|v| v.get())
    };
    assert_eq!(DEFAULT_MAX_CONCURRENT_VERIFY_JOBS.get(), 4);
    // Absent (no block, or a block without the field) is the default of 4.
    assert_eq!(
        effective_max_concurrent_verify_jobs(None).map(|v| v.get()),
        Some(4)
    );
    assert_eq!(cap(None), Some(4));
    // Explicit 0 is the opt-out: unlimited, today's pre-#892 behaviour.
    assert_eq!(cap(Some(0)), None);
    // A positive value is the cap verbatim.
    assert_eq!(cap(Some(1)), Some(1));
    assert_eq!(cap(Some(12)), Some(12));
    assert_eq!(cap(Some(u32::MAX)), Some(u32::MAX as usize));

    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s } }\n";
    let spec: RepositorySpec = from_yaml(&format!(
        "{head}concurrency:\n  maxConcurrentVerifyJobs: 2\n"
    ));
    assert_eq!(
        spec.concurrency.and_then(|c| c.max_concurrent_verify_jobs),
        Some(2)
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["concurrency"]["maxConcurrentVerifyJobs"], 2);
    let zero: RepositorySpec = from_yaml(&format!(
        "{head}concurrency:\n  maxConcurrentVerifyJobs: 0\n"
    ));
    assert_eq!(
        zero.concurrency.and_then(|c| c.max_concurrent_verify_jobs),
        Some(0),
        "0 survives the round trip as written"
    );

    let crd = serde_json::to_value(Repository::crd()).unwrap();
    let field = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["concurrency"]["properties"]["maxConcurrentVerifyJobs"];
    assert!(!field.is_null(), "the field must exist in the schema");
    assert!(field.get("default").is_none(), "no schema default: {field}");
}
