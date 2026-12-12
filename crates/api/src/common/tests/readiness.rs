use super::*;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

#[test]
fn readiness_defaults_when_absent() {
    let spec: crate::SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n",
    );
    assert!(spec.readiness.is_none());
    let eff = effective_policy_readiness(spec.readiness.as_ref());
    assert_eq!(
        eff,
        PolicyReadinessSpec {
            mode: ReadinessMode::Reconciled,
            failure_threshold: 1,
            counted_runs: CountedRuns::All,
        }
    );
    // The constructed default and the resolver agree.
    assert_eq!(eff, PolicyReadinessSpec::default());
    assert_eq!(
        effective_readiness(None),
        ReadinessSpec {
            mode: ReadinessMode::Reconciled,
            failure_threshold: 1,
        }
    );
    // An empty `readiness: {}` decodes to the same defaults (serde half of the
    // materialized defaults).
    let empty: ReadinessSpec = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(empty, ReadinessSpec::default());
    let empty: PolicyReadinessSpec = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(empty, PolicyReadinessSpec::default());
}

#[test]
fn readiness_run_outcome_round_trips() {
    let spec: crate::SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         readiness: { mode: RunOutcome, failureThreshold: 3, countedRuns: ScheduledAndTriggered }\n",
    );
    let r = spec.readiness.as_ref().unwrap();
    assert_eq!(r.mode, ReadinessMode::RunOutcome);
    assert_eq!(r.failure_threshold, 3);
    assert_eq!(r.counted_runs, CountedRuns::ScheduledAndTriggered);
    assert_eq!(effective_policy_readiness(Some(r)), *r);
    let wire = serde_json::to_value(&spec).unwrap();
    assert_eq!(
        wire["readiness"],
        serde_json::json!({
            "mode": "RunOutcome",
            "failureThreshold": 3,
            "countedRuns": "ScheduledAndTriggered",
        })
    );
    let back: crate::SnapshotPolicySpec = serde_json::from_value(wire).unwrap();
    assert_eq!(back, spec);
}

#[test]
fn run_verdict_wire_is_closed_but_decode_tolerant() {
    assert_eq!(RunVerdict::canonical(), vec!["Succeeded", "Failed"]);
    let v: RunVerdict = serde_json::from_value(serde_json::json!("Succeeded")).unwrap();
    assert_eq!(v, RunVerdict::Succeeded);
    let v: RunVerdict = serde_json::from_value(serde_json::json!("Exploded")).unwrap();
    assert_eq!(v, RunVerdict::Unknown("Exploded".into()));
    assert_eq!(serde_json::to_value(&v).unwrap(), "Exploded");
}

/// The JSON schema of `spec.readiness` for a CRD.
fn readiness_schema(
    crd: &k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition,
) -> serde_json::Value {
    let json = serde_json::to_value(crd).unwrap();
    json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["readiness"]
        .clone()
}

#[test]
fn crds_generate() {
    for crd in [
        crate::SnapshotPolicy::crd(),
        crate::SnapshotSchedule::crd(),
        crate::Maintenance::crd(),
    ] {
        let kind = crd.spec.names.kind.clone();
        let r = readiness_schema(&crd);
        assert_eq!(
            r["properties"]["mode"]["default"],
            serde_json::json!("Reconciled"),
            "{kind}: readiness.mode default"
        );
        assert_eq!(
            r["properties"]["failureThreshold"]["default"],
            serde_json::json!(1),
            "{kind}: readiness.failureThreshold default"
        );
        // kube's `JSONSchemaProps.minimum` is an f64, so it round-trips as `1.0`.
        assert_eq!(
            r["properties"]["failureThreshold"]["minimum"].as_f64(),
            Some(1.0),
            "{kind}: readiness.failureThreshold minimum"
        );
    }
    // `countedRuns` is policy-only — an inapplicable knob is unrepresentable.
    let policy = readiness_schema(&crate::SnapshotPolicy::crd());
    assert_eq!(
        policy["properties"]["countedRuns"]["default"],
        serde_json::json!("All")
    );
    for crd in [crate::SnapshotSchedule::crd(), crate::Maintenance::crd()] {
        assert!(readiness_schema(&crd)["properties"]["countedRuns"].is_null());
    }
}
