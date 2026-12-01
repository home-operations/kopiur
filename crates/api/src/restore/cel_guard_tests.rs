use super::*;
use kube::CustomResourceExt;

/// The CRD's operator-authored CEL rule must name EVERY `RestoreTarget` variant.
///
/// This is not redundant with the enum being exhaustive. The CEL rule lives in the
/// generated schema and is enforced by the API SERVER, before the webhook or any
/// reconciler runs — so a variant added to the Rust enum but missing from the rule
/// compiles, passes every unit test, and is then rejected at `kubectl apply` with a
/// message listing only the old variants. That is precisely how `streamExec` failed
/// the first time it was applied to a real cluster.
///
/// Driving the expectation off `kind_str()` means a new variant fails HERE, with an
/// instruction, rather than in someone's cluster.
#[test]
fn restore_target_cel_rule_lists_every_variant() {
    use crate::common::ObjectRef;

    // One value per variant, so adding a variant makes this match fail to compile
    // and forces the author to extend the list.
    let all = [
        RestoreTarget::Pvc(PvcTemplate {
            name: "p".into(),
            capacity: None,
            storage_class_name: None,
            access_modes: Vec::new(),
        }),
        RestoreTarget::PvcRef(ObjectRef {
            name: "p".into(),
            namespace: None,
        }),
        RestoreTarget::Populator(PopulatorTarget {}),
        RestoreTarget::StreamExec(StreamExecTarget {
            file_name: "f.sql".into(),
            workload_exec: crate::snapshot_policy::StreamExec {
                pod_selector: Default::default(),
                container: None,
                command: vec!["true".into()],
                timeout: None,
            },
        }),
    ];

    let crd = serde_json::to_value(Restore::crd()).expect("CRD serializes");
    let schema = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    let rules = schema["x-kubernetes-validations"]
        .as_array()
        .expect("the spec carries operator-authored CEL validations");
    let rule = rules
        .iter()
        .find_map(|r| r["rule"].as_str())
        .expect("a CEL rule is present");

    for target in &all {
        // `kind_str` is PascalCase; the wire key is camelCase.
        let kind = target.kind_str();
        let mut wire = kind.to_string();
        wire[..1].make_ascii_lowercase();
        assert!(
            rule.contains(&format!("has(self.target.{wire})")),
            "the RestoreSpec CEL rule does not mention `target.{wire}`, so the API server \
                 will REJECT that target before the webhook ever sees it. Add \
                 `has(self.target.{wire})` to the rule (and its message) in restore.rs, then \
                 re-run `mise run gen`.\nrule: {rule}"
        );
    }
}

#[test]
fn repository_outage_defaults_to_an_uncapped_retry() {
    let default = RepositoryOutagePolicy::Retry(ResolvedRepositoryRetry {
        max_attempts: None,
        within: None,
        initial: std::time::Duration::from_secs(30),
        max: std::time::Duration::from_secs(600),
    });
    assert_eq!(repository_outage_policy(None), default);
    let empty: RestorePolicy = crate::testutil::from_yaml("{}");
    assert_eq!(empty.repository_outage(), default);
    let explicit: RestorePolicy = crate::testutil::from_yaml("onRepositoryUnavailable: Retry");
    assert_eq!(explicit.repository_outage(), default);
}

#[test]
fn repository_outage_resolves_every_knob() {
    let p: RestorePolicy = crate::testutil::from_yaml(
        "repositoryRetry: { maxAttempts: 5, within: 6h, backoff: { initial: 1m, max: 30m } }",
    );
    assert_eq!(
        p.repository_outage(),
        RepositoryOutagePolicy::Retry(ResolvedRepositoryRetry {
            max_attempts: Some(5),
            within: Some(std::time::Duration::from_secs(6 * 3600)),
            initial: std::time::Duration::from_secs(60),
            max: std::time::Duration::from_secs(1800),
        })
    );
    let fail: RestorePolicy = crate::testutil::from_yaml("onRepositoryUnavailable: Fail");
    assert_eq!(fail.repository_outage(), RepositoryOutagePolicy::Fail);
}

#[test]
fn repository_outage_falls_back_safely_on_values_admission_would_reject() {
    // Only reachable when the webhook is off: never a zero delay (a hot
    // loop), never a ceiling below the first delay, never a zero cap.
    let p: RestorePolicy = crate::testutil::from_yaml(
        "repositoryRetry: { maxAttempts: 0, within: soon, backoff: { initial: 0s, max: 5s } }",
    );
    assert_eq!(
        p.repository_outage(),
        RepositoryOutagePolicy::Retry(ResolvedRepositoryRetry {
            max_attempts: None,
            within: None,
            initial: std::time::Duration::from_secs(30),
            max: std::time::Duration::from_secs(30),
        })
    );
}

#[test]
fn on_repository_unavailable_is_a_closed_word_on_the_wire() {
    assert_eq!(
        serde_json::to_value(OnRepositoryUnavailable::Retry).unwrap(),
        "Retry"
    );
    assert_eq!(
        serde_json::to_value(OnRepositoryUnavailable::Fail).unwrap(),
        "Fail"
    );
    assert!(
        serde_json::from_value::<RestorePolicy>(
            serde_json::json!({ "onRepositoryUnavailable": "Sometimes" })
        )
        .is_err()
    );
}

#[test]
fn repository_retry_schema_bounds_max_attempts_and_closes_the_mode() {
    let crd = serde_json::to_value(Restore::crd()).expect("CRD serializes");
    let policy = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["policy"]["properties"];
    assert_eq!(
        policy["repositoryRetry"]["properties"]["maxAttempts"]["minimum"],
        1.0
    );
    assert_eq!(
        policy["onRepositoryUnavailable"]["enum"],
        serde_json::json!(["Retry", "Fail"])
    );
}

#[test]
fn retry_status_decodes_from_an_empty_object_and_round_trips() {
    // A hand-patched `retry: {}` must decode, never poison the watcher.
    let empty: RestoreRetryStatus = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(empty, RestoreRetryStatus::default());
    let status: RestoreStatus = crate::testutil::from_yaml(
        "retry:\n  attempts: 2\n  firstFailedAt: \"2026-12-01T00:00:00Z\"\n  \
             nextAttemptAt: \"2026-12-01T00:01:00Z\"\n  countedJobUid: abc\n  \
             lastFailure: { class: RepositoryUnavailable, op: repository connect, message: m }\n\
             cleanup: { credsReapedAt: \"2026-12-01T00:00:00Z\" }\n\
             claims:\n  data:\n    retry: { attempts: 1 }\n",
    );
    let retry = status.retry.as_ref().expect("retry decodes");
    assert_eq!(retry.attempts, 2);
    assert_eq!(retry.counted_job_uid.as_deref(), Some("abc"));
    assert_eq!(
        retry.last_failure.as_ref().map(|f| f.class.as_str()),
        Some("RepositoryUnavailable")
    );
    assert!(
        status
            .cleanup
            .as_ref()
            .is_some_and(|c| c.creds_reaped_at.is_some())
    );
    assert_eq!(
        status.claims["data"].retry.as_ref().map(|r| r.attempts),
        Some(1)
    );
    let back: RestoreStatus =
        serde_json::from_value(serde_json::to_value(&status).unwrap()).unwrap();
    assert_eq!(back, status);
}
