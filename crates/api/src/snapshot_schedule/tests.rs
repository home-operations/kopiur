use super::*;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

#[test]
fn backup_schedule_crd_metadata_is_correct() {
    let crd = SnapshotSchedule::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "SnapshotSchedule");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

#[test]
fn failed_jobs_history_limit_schema_default_matches_the_constant() {
    // Context-free default surfaced in the schema (server-side-materialized);
    // safe because effective_failed_jobs_history_limit maps absent → this value.
    let crd = SnapshotSchedule::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    assert_eq!(
        spec["properties"]["failedJobsHistoryLimit"]["default"],
        serde_json::json!(crate::consts::DEFAULT_FAILED_JOBS_HISTORY_LIMIT)
    );
    assert_eq!(
        crate::consts::effective_failed_jobs_history_limit(None),
        crate::consts::DEFAULT_FAILED_JOBS_HISTORY_LIMIT
    );
}

#[test]
fn schedule_deletion_on_schedule_delete_schema_default_is_retain() {
    // Mirrors failed_jobs_history_limit_schema_default_matches_the_constant:
    // a context-free default is safe to server-side-materialize because
    // effective_on_schedule_delete maps an absent sub-object to the same value.
    let crd = SnapshotSchedule::crd();
    let json = serde_json::to_value(&crd).unwrap();
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    assert_eq!(
        spec["properties"]["deletion"]["properties"]["onScheduleDelete"]["default"],
        serde_json::json!("Retain")
    );
    assert_eq!(
        effective_on_schedule_delete(None),
        crate::common::ScheduleDeletePolicy::Retain
    );
}

#[test]
fn schedule_deletion_round_trips_and_absent_stays_none() {
    use crate::common::ScheduleDeletePolicy;

    let spec: SnapshotScheduleSpec = from_yaml(
        "policyRef: { name: pg }\nschedule: { cron: \"H 2 * * *\" }\ndeletion: { onScheduleDelete: Delete }\n",
    );
    assert_eq!(
        spec.deletion.as_ref().map(|d| d.on_schedule_delete),
        Some(ScheduleDeletePolicy::Delete)
    );
    assert_eq!(
        effective_on_schedule_delete(spec.deletion.as_ref()),
        ScheduleDeletePolicy::Delete
    );
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["deletion"]["onScheduleDelete"], "Delete");
    let reparsed: SnapshotScheduleSpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec, reparsed);

    // Absent sub-object stays None (not materialized to Retain client-side).
    let bare: SnapshotScheduleSpec =
        from_yaml("policyRef: { name: pg }\nschedule: { cron: \"H 2 * * *\" }\n");
    assert!(bare.deletion.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("deletion")
            .is_none(),
        "absent deletion must be elided"
    );
    assert_eq!(
        effective_on_schedule_delete(bare.deletion.as_ref()),
        ScheduleDeletePolicy::Retain
    );
}

#[test]
fn schedule_delete_policy_serializes_to_expected_strings() {
    use crate::common::ScheduleDeletePolicy;

    assert_eq!(
        serde_json::to_value(ScheduleDeletePolicy::Retain).unwrap(),
        "Retain"
    );
    assert_eq!(
        serde_json::to_value(ScheduleDeletePolicy::Delete).unwrap(),
        "Delete"
    );
    assert_eq!(
        ScheduleDeletePolicy::default(),
        ScheduleDeletePolicy::Retain
    );
}

#[test]
fn schedule_crd_carries_policy_target_xor_validation() {
    // §10/§15: the spec schema carries the policyRef-XOR-policySelector rule.
    let crd = SnapshotSchedule::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let rules = json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["x-kubernetes-validations"]
        .as_array()
        .expect("spec.x-kubernetes-validations present");
    assert!(rules.iter().any(|r| {
        r["rule"]
            .as_str()
            .is_some_and(|s| s.contains("policySelector"))
    }));
}

#[test]
fn schedule_defaults_carry_static_openapi_defaults_in_crd() {
    // ADR-0005 §1: schedule.runOnCreate (false) and schedule.concurrencyPolicy
    // (Forbid) must carry real schema defaults so they materialize into the
    // stored object / `kubectl explain` and GitOps stops diff-thrashing.
    let crd = SnapshotSchedule::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let schedule = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["properties"]["schedule"]["properties"];
    assert_eq!(
        schedule["runOnCreate"]["default"], false,
        "runOnCreate must emit `default: false`"
    );
    assert_eq!(
        schedule["concurrencyPolicy"]["default"], "Forbid",
        "concurrencyPolicy must emit `default: Forbid`"
    );
}

#[test]
fn schedule_static_defaults_materialize_and_round_trip() {
    // Both fields parse to their defaults when absent AND serialize (not elided),
    // so the materialized value round-trips.
    let spec: SnapshotScheduleSpec =
        from_yaml("policyRef: { name: pg }\nschedule: { cron: \"H 2 * * *\" }\n");
    assert!(!spec.schedule.run_on_create);
    assert_eq!(spec.schedule.concurrency_policy, ConcurrencyPolicy::Forbid);
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["schedule"]["runOnCreate"], false);
    assert_eq!(json["schedule"]["concurrencyPolicy"], "Forbid");
}

#[test]
fn backup_schedule_roundtrip_matches_adr_shape() {
    // Mirrors ADR-0001 §3.5.
    let yaml = r#"
policyRef:
  name: postgres-data
schedule:
  cron: "H 2 * * *"
  jitter: 30m
  timezone: "America/Los_Angeles"
  runOnCreate: false
  suspend: false
  concurrencyPolicy: Forbid
  startingDeadlineSeconds: 600
failedJobsHistoryLimit: 3
"#;
    let spec: SnapshotScheduleSpec = from_yaml(yaml);
    assert_eq!(spec.policy_ref.as_ref().unwrap().name, "postgres-data");
    assert_eq!(spec.schedule.cron, "H 2 * * *");
    assert_eq!(spec.schedule.jitter.as_deref(), Some("30m"));
    assert_eq!(spec.schedule.concurrency_policy, ConcurrencyPolicy::Forbid);
    assert!(!spec.schedule.run_on_create);
    assert_eq!(spec.failed_jobs_history_limit, Some(3));

    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: SnapshotScheduleSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn schedule_defaults_are_gitops_friendly() {
    // Mirrors ADR-0001 §5.1: minimal schedule.
    let spec: SnapshotScheduleSpec = from_yaml(
        "policyRef: { name: postgres-data }\nschedule: { cron: \"H 2 * * *\", jitter: 30m }\n",
    );
    // runOnCreate and suspend default false; concurrency defaults Forbid.
    assert!(!spec.schedule.run_on_create);
    assert!(!spec.schedule.suspend);
    assert_eq!(spec.schedule.concurrency_policy, ConcurrencyPolicy::Forbid);
    // No successfulJobsHistoryLimit exists on the type at all (ADR-0003 §4.4).
}

#[test]
fn concurrency_policy_serializes_to_expected_strings() {
    assert_eq!(
        serde_json::to_value(ConcurrencyPolicy::Forbid).unwrap(),
        "Forbid"
    );
    assert_eq!(
        serde_json::to_value(ConcurrencyPolicy::Allow).unwrap(),
        "Allow"
    );
    assert_eq!(
        serde_json::to_value(ConcurrencyPolicy::Replace).unwrap(),
        "Replace"
    );
    assert_eq!(ConcurrencyPolicy::default(), ConcurrencyPolicy::Forbid);
}

#[test]
fn schedule_status_accepts_both_at_and_scheduled_at() {
    // ADR §3.5 uses `scheduledAt` on lastSchedule and `at` on next/lastSuccessful.
    let status: SnapshotScheduleStatus = from_yaml(
        r#"
lastSchedule:
  scheduledAt: 2026-05-24T02:13:00Z
  snapshotRef: { name: postgres-data-20260524-021300 }
nextSchedule:
  at: 2026-05-25T02:21:00Z
lastSuccessfulSchedule:
  at: 2026-05-24T02:13:00Z
  snapshotRef: { name: postgres-data-20260524-021300 }
consecutiveFailures: 0
"#,
    );
    assert_eq!(
        status.last_schedule.as_ref().unwrap().at.as_deref(),
        Some("2026-05-24T02:13:00Z")
    );
    assert_eq!(
        status.next_schedule.as_ref().unwrap().at.as_deref(),
        Some("2026-05-25T02:21:00Z")
    );
    // Round-trips (serializes back as `at`).
    let json = serde_json::to_value(&status).unwrap();
    let reparsed: SnapshotScheduleStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);
}

#[test]
fn next_schedule_timezone_round_trips() {
    // The pinned-slot timezone (recorded so an effective-timezone change can
    // invalidate the pin) parses from YAML and serializes back unchanged.
    let status: SnapshotScheduleStatus = from_yaml(
        r#"
nextSchedule:
  at: 2026-05-25T09:00:00Z
  timezone: America/Chicago
"#,
    );
    assert_eq!(
        status.next_schedule.as_ref().unwrap().timezone.as_deref(),
        Some("America/Chicago")
    );
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["nextSchedule"]["timezone"], "America/Chicago");
    let reparsed: SnapshotScheduleStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);

    // Absent timezone (legacy pins) stays absent, not `null`.
    let bare: SnapshotScheduleStatus = from_yaml("nextSchedule: { at: 2026-05-25T09:00:00Z }\n");
    assert!(bare.next_schedule.as_ref().unwrap().timezone.is_none());
    let bare_json = serde_json::to_value(&bare).unwrap();
    assert!(bare_json["nextSchedule"].get("timezone").is_none());
}

#[test]
fn next_schedule_jitter_round_trips() {
    // The pinned-slot jitter window (recorded so a change to the effective
    // window — including one inherited from the repository's
    // `scheduleDefaults.jitter` — can invalidate the pin) parses from YAML and
    // serializes back unchanged, alongside the timezone.
    let status: SnapshotScheduleStatus = from_yaml(
        r#"
nextSchedule:
  at: 2026-05-25T09:00:00Z
  timezone: America/Chicago
  jitter: 30m
"#,
    );
    let pin = status.next_schedule.as_ref().unwrap();
    assert_eq!(pin.jitter.as_deref(), Some("30m"));
    assert_eq!(pin.timezone.as_deref(), Some("America/Chicago"));
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["nextSchedule"]["jitter"], "30m");
    let reparsed: SnapshotScheduleStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);
}

#[test]
fn next_schedule_absent_jitter_decodes_and_stays_absent() {
    // Upgrade path: a pin STORED before `jitter` existed must decode (never a
    // deserialization error that would poison the watcher) and must serialize
    // back with no `jitter` key at all — not `null`, which a merge patch would
    // treat as a deliberate deletion and which would also change the stored
    // object's bytes for every pre-upgrade schedule.
    let legacy: SnapshotScheduleStatus = from_yaml(
        r#"
nextSchedule:
  at: 2026-05-25T09:00:00Z
  timezone: America/Chicago
"#,
    );
    let pin = legacy.next_schedule.as_ref().unwrap();
    assert!(pin.jitter.is_none());
    let json = serde_json::to_value(&legacy).unwrap();
    assert!(json["nextSchedule"].get("jitter").is_none());

    // The oldest shape (no timezone either) still decodes.
    let oldest: SnapshotScheduleStatus = from_yaml("nextSchedule: { at: 2026-05-25T09:00:00Z }\n");
    let pin = oldest.next_schedule.as_ref().unwrap();
    assert!(pin.jitter.is_none() && pin.timezone.is_none());
    assert_eq!(
        serde_json::to_value(&oldest).unwrap()["nextSchedule"],
        serde_json::json!({ "at": "2026-05-25T09:00:00Z" }),
        "a legacy pin must round-trip byte-identically"
    );
}

#[test]
fn schedule_status_last_completed_run_round_trips() {
    use crate::common::RunVerdict;
    let status: SnapshotScheduleStatus = from_yaml(
        "lastCompletedRun:\n  \
           at: \"2026-12-11T02:00:00Z\"\n  \
           completedAt: \"2026-12-11T02:07:31Z\"\n  \
           verdict: Failed\n  \
           succeeded: 3\n  \
           failed: 1\n  \
           failedSnapshots: [ nightly-20261211020000-ab12cd ]\n",
    );
    let run = status.last_completed_run.as_ref().unwrap();
    assert_eq!(run.at, "2026-12-11T02:00:00Z");
    assert_eq!(run.completed_at, "2026-12-11T02:07:31Z");
    assert_eq!(run.verdict, RunVerdict::Failed);
    assert_eq!((run.succeeded, run.failed), (3, 1));
    assert_eq!(run.failed_snapshots, vec!["nightly-20261211020000-ab12cd"]);
    let wire = serde_json::to_value(&status).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({ "lastCompletedRun": {
            "at": "2026-12-11T02:00:00Z",
            "completedAt": "2026-12-11T02:07:31Z",
            "verdict": "Failed",
            "succeeded": 3,
            "failed": 1,
            "failedSnapshots": ["nightly-20261211020000-ab12cd"],
        } })
    );
    let back: SnapshotScheduleStatus = serde_json::from_value(wire).unwrap();
    assert_eq!(back, status);

    // `readiness` on the spec: absent resolves to the defaults.
    let spec: SnapshotScheduleSpec =
        from_yaml("policyRef: { name: p }\nschedule: { cron: \"0 2 * * *\" }\n");
    assert_eq!(
        crate::common::effective_readiness(spec.readiness.as_ref()),
        crate::common::ReadinessSpec::default()
    );
}
