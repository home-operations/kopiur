use super::*;
use crate::error::SnapshotError;

// --- validate_backup_deletion_policy ---

#[test]
fn discovered_accepts_none_and_retain() {
    assert!(validate_backup_deletion_policy(Origin::Discovered, None).is_ok());
    assert!(
        validate_backup_deletion_policy(Origin::Discovered, Some(DeletionPolicy::Retain)).is_ok()
    );
}

#[test]
fn discovered_rejects_delete_and_orphan() {
    assert_eq!(
        validate_backup_deletion_policy(Origin::Discovered, Some(DeletionPolicy::Delete))
            .unwrap_err(),
        ValidationError::Snapshot(SnapshotError::DiscoveredMustRetain {
            got: "Delete".to_string()
        })
    );
    assert!(matches!(
        validate_backup_deletion_policy(Origin::Discovered, Some(DeletionPolicy::Orphan)),
        Err(ValidationError::Snapshot(
            SnapshotError::DiscoveredMustRetain { .. }
        ))
    ));
}

#[test]
fn produced_origins_accept_any_policy() {
    for o in [Origin::Scheduled, Origin::Manual] {
        for p in [
            None,
            Some(DeletionPolicy::Delete),
            Some(DeletionPolicy::Retain),
            Some(DeletionPolicy::Orphan),
        ] {
            assert!(validate_backup_deletion_policy(o, p).is_ok());
        }
    }
}

#[test]
fn adopted_and_replicated_accept_any_policy() {
    // Unlike `discovered`, an adopted row was deliberately re-attached to a
    // SnapshotPolicy so it is managed like a produced backup — any deletionPolicy
    // (including None/Delete/Orphan) is legal. A replicated copy CR is likewise
    // operator-managed (its replication run minted BOTH the dest manifest and
    // the CR), so any policy is legal there too.
    for o in [Origin::Adopted, Origin::Replicated] {
        for p in [
            None,
            Some(DeletionPolicy::Delete),
            Some(DeletionPolicy::Retain),
            Some(DeletionPolicy::Orphan),
        ] {
            assert!(validate_backup_deletion_policy(o, p).is_ok(), "{o:?}");
        }
    }
}

#[test]
fn backup_aggregate_rejects_discovered_delete() {
    let spec = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: None,
        failure_policy: None,
        description: None,
        deletion_policy: Some(DeletionPolicy::Delete),
        on_schedule_delete: None,
        pin: false,
        mover: None,
    };
    let errs = validate_backup(&spec, Some(Origin::Discovered));
    assert_eq!(errs.len(), 1);
    assert!(matches!(
        errs[0],
        ValidationError::Snapshot(SnapshotError::DiscoveredMustRetain { .. })
    ));
}

// --- validate_backup_on_schedule_delete ---

#[test]
fn discovered_and_adopted_on_schedule_delete_is_rejected_for_either_variant() {
    for origin in [Origin::Discovered, Origin::Adopted, Origin::Replicated] {
        for v in [ScheduleDeletePolicy::Retain, ScheduleDeletePolicy::Delete] {
            let err = validate_backup_on_schedule_delete(origin, Some(v)).unwrap_err();
            match &err {
                ValidationError::Snapshot(SnapshotError::DiscoveredCannotSetOnScheduleDelete {
                    origin: o,
                    got,
                }) => {
                    assert_eq!(*o, origin.label_value());
                    assert_eq!(got, &format!("{v:?}"));
                }
                other => panic!("expected DiscoveredCannotSetOnScheduleDelete, got {other:?}"),
            }
            // The message names the origin, the field, and the fix.
            let msg = err.to_string();
            assert!(msg.contains(origin.label_value()), "{msg}");
            assert!(msg.contains("onScheduleDelete"), "{msg}");
            assert!(msg.contains("Fix: remove spec.onScheduleDelete"), "{msg}");
        }
        // Absent is fine.
        assert!(validate_backup_on_schedule_delete(origin, None).is_ok());
    }
}

#[test]
fn scheduled_and_manual_accept_on_schedule_delete() {
    for origin in [Origin::Scheduled, Origin::Manual] {
        for v in [
            None,
            Some(ScheduleDeletePolicy::Retain),
            Some(ScheduleDeletePolicy::Delete),
        ] {
            assert!(
                validate_backup_on_schedule_delete(origin, v).is_ok(),
                "{origin:?} + {v:?} should be accepted"
            );
        }
    }
}

#[test]
fn backup_aggregate_rejects_discovered_on_schedule_delete() {
    let spec = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: None,
        failure_policy: None,
        description: None,
        deletion_policy: None,
        on_schedule_delete: Some(ScheduleDeletePolicy::Retain),
        pin: false,
        mover: None,
    };
    let errs = validate_backup(&spec, Some(Origin::Discovered));
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::Snapshot(SnapshotError::DiscoveredCannotSetOnScheduleDelete { .. })
    )));
}

#[test]
fn backup_aggregate_with_unparseable_origin_skips_gated_rules_but_not_the_rest() {
    // `None` = the caller could not parse the origin marker. The origin-GATED
    // rules are skipped (the controller's conservative resolution makes the
    // fields inert; refusing would wedge finalizer removal under version
    // skew)…
    let gated_only = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: None,
        failure_policy: None,
        description: None,
        deletion_policy: Some(DeletionPolicy::Delete),
        on_schedule_delete: Some(ScheduleDeletePolicy::Retain),
        pin: false,
        mover: None,
    };
    assert!(validate_backup(&gated_only, None).is_empty());

    // …but the origin-INDEPENDENT rules still run (an empty tag key is
    // invalid for every origin).
    let bad_tags = SnapshotSpec {
        tags: Some(std::collections::BTreeMap::from([(
            String::new(),
            "v".to_string(),
        )])),
        ..gated_only
    };
    assert!(!validate_backup(&bad_tags, None).is_empty());
}

// --- Snapshot.spec.mover (#464) ---

#[test]
fn snapshot_mover_rejects_requests_exceeding_limits() {
    use crate::snapshot::SnapshotSpec;
    let spec: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 resources:\n\
         \x20   requests: { memory: 4Gi }\n\
         \x20   limits: { memory: 1Gi }\n",
    );
    let errs = validate_backup(&spec, Some(Origin::Manual));
    assert_eq!(errs.len(), 1, "{errs:?}");
    match &errs[0] {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(field, "Snapshot mover resources.requests.memory");
            assert!(reason.contains("exceeds limit"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }
}

#[test]
fn snapshot_mover_rejects_the_restore_only_snapshot_inherit() {
    use crate::snapshot::SnapshotSpec;
    let spec: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 inheritSecurityContextFrom: { snapshot: {} }\n",
    );
    let errs = validate_backup(&spec, Some(Origin::Manual));
    assert_eq!(errs.len(), 1, "{errs:?}");
    match &errs[0] {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(field, "snapshot.mover.inheritSecurityContextFrom.snapshot");
            assert!(reason.contains("restore-only"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }
}

#[test]
fn snapshot_mover_admits_pvc_consumer_and_a_plain_override() {
    use crate::snapshot::SnapshotSpec;
    // `pvcConsumer` is deliberately ADMITTED: `validate_backup` is client-free, so it
    // cannot see whether the referenced policy has a source PVC to derive a consumer
    // from. The controller resolves it and parks the run with a named reason when it
    // cannot — better than an admission refusal built on missing information.
    let consumer: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 inheritSecurityContextFrom: { pvcConsumer: {} }\n",
    );
    assert!(
        validate_backup(&consumer, Some(Origin::Manual)).is_empty(),
        "pvcConsumer must be admitted on a Snapshot"
    );

    let plain: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 resources: { requests: { memory: 2Gi } }\n\
         \x20 securityContext: { runAsUser: 1000 }\n\
         \x20 cache: { capacity: 20Gi }\n\
         \x20 ttlSecondsAfterFinished: 60\n",
    );
    assert!(validate_backup(&plain, Some(Origin::Manual)).is_empty());
    let m = plain.mover.as_ref().expect("mover decoded");
    assert_eq!(
        m.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000)
    );
    assert_eq!(
        m.cache.as_ref().and_then(|c| c.capacity.as_deref()),
        Some("20Gi")
    );
    assert_eq!(m.ttl_seconds_after_finished, Some(60));
}

#[test]
fn effective_backup_mover_layers_snapshot_over_policy() {
    use crate::snapshot::{SnapshotSpec, effective_backup_mover};
    use crate::snapshot_policy::SnapshotPolicySpec;

    let policy: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         mover:\n\
         \x20 securityContext: { runAsUser: 1000 }\n\
         \x20 cache: { capacity: 8Gi, contentCacheSizeMb: 4096 }\n\
         \x20 ttlSecondsAfterFinished: 3600\n",
    );
    let snapshot: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 cache: { contentCacheSizeMb: 16384 }\n\
         \x20 resources: { requests: { memory: 4Gi } }\n",
    );

    let merged = effective_backup_mover(&snapshot, &policy).expect("both layers present");
    // Snapshot-set field wins…
    assert_eq!(
        merged.cache.as_ref().and_then(|c| c.content_cache_size_mb),
        Some(16384)
    );
    // …snapshot-only field lands…
    assert_eq!(
        merged
            .resources
            .as_ref()
            .and_then(|r| r.requests.as_ref())
            .and_then(|r| r.get("memory"))
            .map(|q| q.0.as_str()),
        Some("4Gi")
    );
    // …and everything the snapshot omits falls through to the policy.
    assert_eq!(
        merged.cache.as_ref().and_then(|c| c.capacity.as_deref()),
        Some("8Gi")
    );
    assert_eq!(
        merged.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000)
    );
    assert_eq!(merged.ttl_seconds_after_finished, Some(3600));

    // Either layer alone passes through verbatim; neither yields None (so a
    // pre-feature Snapshot resolves exactly as before).
    let bare: SnapshotSpec = crate::testutil::from_yaml("policyRef: { name: pg }\n");
    assert_eq!(
        effective_backup_mover(&bare, &policy).as_ref(),
        policy.mover.as_ref()
    );
    let mut policy_no_mover = policy.clone();
    policy_no_mover.mover = None;
    assert_eq!(
        effective_backup_mover(&snapshot, &policy_no_mover).as_ref(),
        snapshot.mover.as_ref()
    );
    assert!(effective_backup_mover(&bare, &policy_no_mover).is_none());
}
