use super::*;
use crate::error::{ReplicationError, RepositoryError, ScheduleError};

#[test]
fn srepl_valid_full_spec_has_no_errors() {
    use crate::common::{MigrateThrottle, Throttle};
    use crate::snapshot_replication::{
        IdentityMatcher, IdentitySelection, MigrateOptions, PolicyCopyMode, Pruning, SelectionSpec,
    };
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "nas-primary", None),
        srepl_ref(RepositoryKind::ClusterRepository, "offsite", None),
        "0 6 * * *",
    );
    spec.schedule.jitter = Some("30m".into());
    spec.schedule.timezone = Some("America/Chicago".into());
    spec.selection = Some(SelectionSpec {
        identities: Some(IdentitySelection {
            include: vec![IdentityMatcher {
                username: Some("pg-*".into()),
                hostname: None,
                source_path: None,
            }],
            exclude: vec![IdentityMatcher {
                username: None,
                hostname: None,
                source_path: Some("/scratch/*".into()),
            }],
        }),
        latest_only: true,
    });
    spec.migrate = Some(MigrateOptions {
        parallel: Some(4),
        policies: PolicyCopyMode::Copy,
        throttle: Some(MigrateThrottle {
            source: Some(Throttle {
                download_bytes_per_second: Some(20 * 1024 * 1024),
                ..Default::default()
            }),
            destination: Some(Throttle {
                upload_bytes_per_second: Some(5 * 1024 * 1024),
                write_ops_per_second: Some(50),
                ..Default::default()
            }),
        }),
    });
    spec.pruning = Some(Pruning::Retention(Retention {
        keep_daily: Some(7),
        ..Default::default()
    }));
    assert_eq!(validate_snapshot_replication(&spec), vec![]);
}

#[test]
fn srepl_rejects_bad_refs_on_both_sides() {
    // A namespace on a ClusterRepository ref is rejected for EACH offending ref
    // independently — the aggregate accumulates rather than stopping at the first.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::ClusterRepository, "a", Some("oops-src")),
        srepl_ref(RepositoryKind::ClusterRepository, "b", Some("oops-dst")),
        "0 6 * * *",
    );
    let errs = validate_snapshot_replication(&spec);
    let forbidden: Vec<_> = errs
        .iter()
        .filter(|e| {
            matches!(
                e,
                ValidationError::Repository(RepositoryError::ClusterRepoNamespaceForbidden { .. })
            )
        })
        .collect();
    assert_eq!(
        forbidden.len(),
        2,
        "both refs must be flagged, got {errs:?}"
    );
}

#[test]
fn srepl_rejects_literal_self_target() {
    // Same kind + name, both namespaces absent → both resolve to this CR's own
    // namespace → self-target.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "nas-primary", None),
        srepl_ref(RepositoryKind::Repository, "nas-primary", None),
        "0 6 * * *",
    );
    let errs = validate_snapshot_replication(&spec);
    match errs.as_slice() {
        [
            ValidationError::Replication(ReplicationError::SnapshotReplicationSelfTarget {
                kind,
                name,
            }),
        ] => {
            assert_eq!(kind, "Repository");
            assert_eq!(name, "nas-primary");
        }
        other => panic!("expected exactly the self-target error, got {other:?}"),
    }
    // The message is what/why/fix for a rejected kubectl apply.
    let msg = errs[0].to_string();
    assert!(msg.contains("nas-primary"), "{msg}");
    assert!(msg.contains("different repository"), "{msg}");

    // Same for a shared ClusterRepository (namespace is structurally absent).
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::ClusterRepository, "shared", None),
        srepl_ref(RepositoryKind::ClusterRepository, "shared", None),
        "0 6 * * *",
    );
    assert!(
        validate_snapshot_replication(&spec)
            .iter()
            .any(|e| matches!(
                e,
                ValidationError::Replication(
                    ReplicationError::SnapshotReplicationSelfTarget { .. }
                )
            ))
    );
    // Same kind+name with an explicit equal namespace on both sides.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "nas-primary", Some("backups")),
        srepl_ref(RepositoryKind::Repository, "nas-primary", Some("backups")),
        "0 6 * * *",
    );
    assert!(
        validate_snapshot_replication(&spec)
            .iter()
            .any(|e| matches!(
                e,
                ValidationError::Replication(
                    ReplicationError::SnapshotReplicationSelfTarget { .. }
                )
            ))
    );
}

#[test]
fn srepl_self_target_needs_kind_name_and_namespace_to_all_match() {
    // Different kind: a Repository and a ClusterRepository sharing a name are
    // different objects.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "shared", None),
        srepl_ref(RepositoryKind::ClusterRepository, "shared", None),
        "0 6 * * *",
    );
    assert!(validate_snapshot_replication(&spec).is_empty());
    // Different explicit namespaces.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "repo", Some("a")),
        srepl_ref(RepositoryKind::Repository, "repo", Some("b")),
        "0 6 * * *",
    );
    assert!(validate_snapshot_replication(&spec).is_empty());
    // None vs Some is undecidable spec-only (Some(ns) may or may not be this
    // CR's namespace) — the pure validator must NOT guess; the webhook's
    // resolved-backend comparison is the backstop.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "repo", None),
        srepl_ref(RepositoryKind::Repository, "repo", Some("elsewhere")),
        "0 6 * * *",
    );
    assert!(validate_snapshot_replication(&spec).is_empty());
}

#[test]
fn srepl_rejects_bad_cron_timezone_and_jitter_together() {
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "not a cron",
    );
    spec.schedule.timezone = Some("America/Chicgo".into());
    spec.schedule.jitter = Some("30 parsecs".into());
    let errs = validate_snapshot_replication(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Schedule(ScheduleError::InvalidCron { .. })
        )),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Schedule(ScheduleError::InvalidTimezone { .. })
        )),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field == "SnapshotReplication spec.schedule.jitter"
        )),
        "{errs:?}"
    );
    assert_eq!(errs.len(), 3, "all three problems in one apply: {errs:?}");
}

#[test]
fn srepl_mover_inherit_is_rejected_with_the_adapted_message() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.mover = Some(mover_with_inherit(InheritSecurityContextFrom::Snapshot(
        SnapshotInherit {},
    )));
    let errs = validate_snapshot_replication(&spec);
    match errs.as_slice() {
        [ValidationError::InvalidFieldValue { field, reason }] => {
            assert_eq!(
                field,
                "SnapshotReplication spec.mover.inheritSecurityContextFrom"
            );
            assert!(reason.contains("snapshot-replication mover"), "{reason}");
            assert!(reason.contains("there is no workload"), "{reason}");
        }
        other => panic!("expected the inherit rejection, got {other:?}"),
    }
}

#[test]
fn srepl_plain_mover_is_accepted() {
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.mover = Some(crate::common::MoverSpec::default());
    assert!(validate_snapshot_replication(&spec).is_empty());
}
