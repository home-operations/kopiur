use super::*;

#[test]
fn backup_crd_metadata_is_correct() {
    let crd = Snapshot::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "Snapshot");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

#[test]
fn backup_manual_roundtrip_matches_adr_shape() {
    // Mirrors ADR-0001 §3.4 spec block + §5.6.
    let yaml = r#"
policyRef: { name: postgres-data }
tags:
  reason: "scheduled-nightly"
failurePolicy:
  backoffLimit: 2
  activeDeadlineSeconds: 7200
deletionPolicy: Delete
"#;
    let spec: SnapshotSpec = from_yaml(yaml);
    assert_eq!(spec.policy_ref.as_ref().unwrap().name, "postgres-data");
    assert_eq!(spec.tags.as_ref().unwrap()["reason"], "scheduled-nightly");
    assert_eq!(spec.failure_policy.as_ref().unwrap().backoff_limit, Some(2));
    assert_eq!(spec.deletion_policy, Some(DeletionPolicy::Delete));

    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: SnapshotSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn backup_discovered_spec_is_empty() {
    // Discovered backups carry no spec fields.
    let spec: SnapshotSpec = from_yaml("{}\n");
    assert!(spec.policy_ref.is_none());
    assert!(spec.deletion_policy.is_none());
    assert!(spec.repository.is_none());
    // Empty spec serializes to an empty object (all fields skip).
    assert_eq!(serde_json::to_value(&spec).unwrap(), serde_json::json!({}));
}

#[test]
fn backup_spec_repository_pin_round_trips_and_absent_stays_absent() {
    use crate::common::RepositoryKind;
    // The mint-time pin a multi-repo fan-out child / replication copy CR
    // carries (nothing stamps it yet — the field is decode/encode-ready).
    let spec: SnapshotSpec = from_yaml("repository: { kind: ClusterRepository, name: offsite }\n");
    let pin = spec.repository.as_ref().expect("pin decoded");
    assert_eq!(pin.kind, RepositoryKind::ClusterRepository);
    assert_eq!(pin.name, "offsite");
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["repository"]["name"], "offsite");
    let reparsed: SnapshotSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Legacy single-repo children stay byte-identical: absent is elided.
    let bare: SnapshotSpec = from_yaml("policyRef: { name: postgres-data }\n");
    assert!(bare.repository.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("repository")
            .is_none(),
        "absent repository pin must be elided"
    );
}

#[test]
fn deletion_policy_serializes_to_expected_strings() {
    assert_eq!(
        serde_json::to_value(DeletionPolicy::Delete).unwrap(),
        "Delete"
    );
    assert_eq!(
        serde_json::to_value(DeletionPolicy::Retain).unwrap(),
        "Retain"
    );
    assert_eq!(
        serde_json::to_value(DeletionPolicy::Orphan).unwrap(),
        "Orphan"
    );
    // DeletionPolicy is Copy (ADR-0003 §4.5).
    let p = DeletionPolicy::Retain;
    let _copy = p;
    assert_eq!(p, DeletionPolicy::Retain);
}

#[test]
fn on_schedule_delete_round_trips_and_absent_stays_absent() {
    let yaml = r#"
policyRef: { name: postgres-data }
deletionPolicy: Delete
onScheduleDelete: Delete
"#;
    let spec: SnapshotSpec = from_yaml(yaml);
    assert_eq!(spec.on_schedule_delete, Some(ScheduleDeletePolicy::Delete));
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["onScheduleDelete"], "Delete");
    let reparsed: SnapshotSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent stays absent (no schema default — the safety default lives in
    // the controller resolver, not here).
    let bare: SnapshotSpec = from_yaml("policyRef: { name: postgres-data }\n");
    assert!(bare.on_schedule_delete.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("onScheduleDelete")
            .is_none(),
        "absent onScheduleDelete must be elided"
    );
}

#[test]
fn pruned_by_parse_is_the_exact_inverse_of_annotation_value() {
    let all = [
        PrunedBy::Retention,
        PrunedBy::FailedHistory,
        PrunedBy::PolicyCascade,
        PrunedBy::ReplicationRetention,
        PrunedBy::ReplacedRun,
        PrunedBy::MissingCopy,
    ];
    assert_eq!(PrunedBy::ALL, all, "PrunedBy::ALL must list every variant");
    // The `concurrencyPolicy: Replace` stamp, pinned as a literal: it is a
    // wire value the finalizer parses, so a rename would silently reclassify
    // every replaced run as an EXTERNAL deletion and push the repository's
    // mass-deletion breaker toward tripping on every busy schedule.
    assert_eq!(PrunedBy::ReplacedRun.annotation_value(), "replaced-run");
    assert_eq!(PrunedBy::parse("replaced-run"), Some(PrunedBy::ReplacedRun));
    assert_eq!(PrunedBy::parse("replaced_run"), None);
    // The mover writes this one and the controller reads it: a rename would
    // send a stale copy's delete back to the repository (#935).
    assert_eq!(
        PrunedBy::MissingCopy.annotation_value(),
        "replication-missing-copy"
    );
    for variant in all {
        assert_eq!(
            PrunedBy::parse(variant.annotation_value()),
            Some(variant),
            "{variant:?}"
        );
    }
    // Unrecognized ⇒ None ⇒ the finalizer classifies the deletion EXTERNAL
    // (breaker-relevant) — a missed parse arm here would silently invert a
    // new operator prune into a breaker-held external wave.
    assert_eq!(PrunedBy::parse("garbage"), None);
    assert_eq!(PrunedBy::parse("replication_retention"), None);
}

#[test]
fn origin_and_phase_serialize_to_expected_strings() {
    assert_eq!(
        serde_json::to_value(Origin::Scheduled).unwrap(),
        "scheduled"
    );
    assert_eq!(serde_json::to_value(Origin::Manual).unwrap(), "manual");
    assert_eq!(
        serde_json::to_value(Origin::Discovered).unwrap(),
        "discovered"
    );
    assert_eq!(serde_json::to_value(Origin::Adopted).unwrap(), "adopted");
    assert_eq!(
        serde_json::to_value(Origin::Replicated).unwrap(),
        "replicated"
    );
    assert_eq!(
        serde_json::to_value(SnapshotPhase::Succeeded).unwrap(),
        "Succeeded"
    );
    assert_eq!(
        serde_json::to_value(SnapshotPhase::Deleting).unwrap(),
        "Deleting"
    );
}
