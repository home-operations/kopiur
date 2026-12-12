//! Example 52 (#871, "Gate deploys on backup health" in docs/…/gitops.mdx) and
//! the `readiness` block example 08 teaches: the run-outcome knobs must survive
//! the round trip AND pass the shared admission validators (plus the
//! admission-only extras the webhook adds), and the Flux half must name the
//! objects the storage half actually defines without health-checking the PVC
//! (a WaitForFirstConsumer claim binds only once the gated app mounts it).
//!
//! `examples_match_crd_shapes` already proves every document deserializes. It
//! cannot catch the failure that matters here: an optional block silently
//! dropping (a misspelled `readiness`/`trigger` key deserializes to `None`), at
//! which point the documented deploy gate is a no-op and the app upgrades with
//! no backup. YAML is parsed the cluster's way: YAML -> `serde_json::Value` ->
//! typed.

use kopiur_api::common::{CountedRuns, ReadinessMode};
use kopiur_api::snapshot_policy::{OnNoSources, TriggerConcurrency};
use kopiur_api::{MaintenanceSpec, SnapshotPolicySpec, SnapshotScheduleSpec};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::Path;

/// Every YAML document of `deploy/examples/<file>`.
fn docs(file: &str) -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/examples")
        .join(file);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {file}: {e}"));
    let docs: Vec<Value> = serde_saphyr::from_multiple(&text).expect("yaml docs");
    docs.into_iter().filter(|d| !d.is_null()).collect()
}

/// The one document of `kind` (and `name`, when given) in `docs`.
fn find<'a>(docs: &'a [Value], kind: &str, name: Option<&str>) -> &'a Value {
    docs.iter()
        .find(|d| {
            d["kind"].as_str() == Some(kind)
                && name.is_none_or(|n| d["metadata"]["name"].as_str() == Some(n))
        })
        .unwrap_or_else(|| panic!("no {kind} {name:?} document"))
}

fn spec<T: DeserializeOwned>(doc: &Value) -> T {
    serde_json::from_value(doc["spec"].clone()).expect("spec matches the CRD type")
}

#[test]
fn the_backup_gate_policy_keeps_its_readiness_and_trigger_and_admits() {
    let docs = docs("52-gitops-backup-gate.yaml");
    let policy: SnapshotPolicySpec = spec(find(&docs, "SnapshotPolicy", Some("myapp-data")));

    let r = policy.readiness.expect("spec.readiness must survive");
    assert_eq!(r.mode, ReadinessMode::RunOutcome, "the gate is opt-in");
    assert_eq!(r.failure_threshold, 1);
    assert_eq!(r.counted_runs, CountedRuns::All);

    let t = policy.trigger.as_ref().expect("spec.trigger must survive");
    assert_eq!(
        t.manual.as_deref(),
        Some("${APP_IMAGE}"),
        "the token is the Flux-substituted image reference"
    );
    assert_eq!(t.on_no_sources, OnNoSources::Defer);
    assert_eq!(t.concurrency, TriggerConcurrency::Wait);

    // What the webhook runs for a SnapshotPolicy: the shared validator plus the
    // admission-only extras.
    let mut errs = kopiur_api::validate::validate_backup_config(&policy);
    errs.extend(kopiur_api::validate::validate_backup_config_admission_extras(&policy));
    errs.extend(kopiur_api::validate::validate_cache_legacy_budgets_for(
        &policy, None,
    ));
    errs.extend(kopiur_api::validate::validate_legacy_extra_args(
        &policy, None,
    ));
    assert!(errs.is_empty(), "example 52 policy refused: {errs:?}");
}

#[test]
fn the_backup_gate_schedule_targets_the_policy_and_gates() {
    let docs = docs("52-gitops-backup-gate.yaml");
    let schedule: SnapshotScheduleSpec =
        spec(find(&docs, "SnapshotSchedule", Some("myapp-data-12h")));
    let r = schedule.readiness.expect("spec.readiness must survive");
    assert_eq!(r.mode, ReadinessMode::RunOutcome);
    assert_eq!(r.failure_threshold, 1);
    assert_eq!(
        schedule.policy_ref.as_ref().map(|p| p.name.as_str()),
        Some("myapp-data")
    );
    let mut errs = kopiur_api::validate::validate_backup_schedule(&schedule);
    errs.extend(kopiur_api::validate::validate_backup_schedule_admission_extras(&schedule));
    assert!(errs.is_empty(), "example 52 schedule refused: {errs:?}");
}

/// The Flux half is not a kopiur type, so only this test checks it: the storage
/// Kustomization must health-check the exact objects example 52 defines and
/// substitute the variable the trigger reads, and the app must depend on it.
#[test]
fn the_flux_half_health_checks_the_storage_objects() {
    let storage = docs("52-gitops-backup-gate.yaml");
    let flux = docs("52-gitops-backup-gate-flux.yaml");
    let ks = find(&flux, "Kustomization", Some("myapp-storage"));

    let checks = ks["spec"]["healthChecks"].as_array().expect("healthChecks");
    for (kind, name) in [
        ("SnapshotPolicy", "myapp-data"),
        ("SnapshotSchedule", "myapp-data-12h"),
    ] {
        let obj = find(&storage, kind, Some(name));
        assert!(
            checks.iter().any(|c| c["kind"] == kind
                && c["name"] == name
                && c["namespace"] == obj["metadata"]["namespace"]
                && c["apiVersion"] == obj["apiVersion"]),
            "myapp-storage must health-check {kind}/{name}: {checks:?}"
        );
    }
    assert!(
        !checks.iter().any(|c| c["kind"] == "PersistentVolumeClaim"),
        "health-checking the PVC deadlocks on WaitForFirstConsumer storage: {checks:?}"
    );
    assert!(
        ks["spec"]["postBuild"]["substitute"]["APP_IMAGE"].is_string(),
        "myapp-storage must substitute the APP_IMAGE the trigger token reads"
    );

    let app = find(&flux, "Kustomization", Some("myapp-app"));
    assert!(
        app["spec"]["dependsOn"]
            .as_array()
            .is_some_and(|d| d.iter().any(|x| x["name"] == "myapp-storage")),
        "myapp-app must dependsOn myapp-storage"
    );
}

#[test]
fn the_standalone_maintenance_example_keeps_its_readiness_and_admits() {
    let docs = docs("08-maintenance.yaml");
    let m: MaintenanceSpec = spec(find(&docs, "Maintenance", None));
    let r = m.readiness.expect("spec.readiness must survive");
    assert_eq!(r.mode, ReadinessMode::RunOutcome);
    assert_eq!(r.failure_threshold, 2);
    let mut errs = kopiur_api::validate::validate_maintenance(&m);
    errs.extend(kopiur_api::validate::validate_maintenance_admission_extras(
        &m,
    ));
    assert!(errs.is_empty(), "example 08 Maintenance refused: {errs:?}");
}
