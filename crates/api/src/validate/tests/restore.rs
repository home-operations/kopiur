use super::*;
use crate::error::RestoreError;

#[test]
fn restore_identity_requires_repository() {
    use crate::restore::IdentitySource;
    let spec = restore_with(
        RestoreSource::Identity(IdentitySource {
            username: "u".into(),
            hostname: "h".into(),
            source_path: None,
            snapshot_id: None,
            as_of: None,
            offset: None,
        }),
        None,
    );
    assert_eq!(
        validate_restore(&spec).unwrap_err(),
        ValidationError::Restore(RestoreError::RestoreSourceRepositoryRequired)
    );
}

#[test]
fn restore_identity_with_repository_ok() {
    use crate::restore::IdentitySource;
    let spec = restore_with(
        RestoreSource::Identity(IdentitySource {
            username: "u".into(),
            hostname: "h".into(),
            source_path: None,
            snapshot_id: None,
            as_of: None,
            offset: None,
        }),
        Some(repo_ref(RepositoryKind::Repository, Some("backups"))),
    );
    assert!(validate_restore(&spec).is_ok());
}

#[test]
fn restore_backup_ref_does_not_require_repository() {
    use crate::common::ObjectRef;
    let spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    assert!(validate_restore(&spec).is_ok());
}

#[test]
fn restore_pvc_target_requires_name() {
    use crate::common::ObjectRef;
    use crate::restore::PvcTemplate;
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    spec.target = RestoreTarget::Pvc(PvcTemplate {
        name: "  ".into(),
        storage_class_name: None,
        capacity: None,
        access_modes: vec![],
    });
    assert!(matches!(
        validate_restore(&spec),
        Err(ValidationError::MissingRequiredField { .. })
    ));
}

#[test]
fn restore_pvc_target_requires_capacity() {
    use crate::common::ObjectRef;
    use crate::restore::PvcTemplate;
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    // The operator creates this PVC, so it must be told the size.
    spec.target = RestoreTarget::Pvc(PvcTemplate {
        name: "restored".into(),
        storage_class_name: None,
        capacity: None,
        access_modes: vec![],
    });
    assert!(matches!(
        validate_restore(&spec),
        Err(ValidationError::MissingRequiredField { field }) if field.contains("capacity")
    ));
    spec.target = RestoreTarget::Pvc(PvcTemplate {
        name: "restored".into(),
        storage_class_name: None,
        capacity: Some("10Gi".into()),
        access_modes: vec![],
    });
    assert!(validate_restore(&spec).is_ok());
}

#[test]
fn restore_options_parallel_must_be_at_least_one() {
    // M2 flag sweep: options.parallel is a count knob (require_min, same shared
    // helper as RepositoryReplication.spec.sync.parallel) — 0 would otherwise
    // silently reach kopia's argv as `--parallel 0`.
    use crate::common::ObjectRef;
    use crate::restore::RestoreOptions;
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    spec.options = Some(RestoreOptions {
        parallel: Some(0),
        ..Default::default()
    });
    let errs = validate_restore_spec(&spec);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidFieldValue { field, .. } if field.contains("parallel"))),
        "expected an InvalidFieldValue for options.parallel, got {errs:?}"
    );

    spec.options = Some(RestoreOptions {
        parallel: Some(4),
        ..Default::default()
    });
    assert!(validate_restore_spec(&spec).is_empty());
}

#[test]
fn restore_as_of_must_be_rfc3339_and_message_says_how_to_fix() {
    use crate::restore::FromPolicy;
    let spec = restore_with(
        RestoreSource::FromPolicy(FromPolicy {
            name: "pg".into(),
            namespace: None,
            as_of: Some("yesterday".into()),
            offset: 0,
            source_path: None,
        }),
        None,
    );
    let err = validate_restore(&spec).unwrap_err();
    assert!(matches!(err, ValidationError::InvalidFieldValue { .. }));
    // The message a human acts on: names the field, the bad value, and the fix.
    let msg = err.to_string();
    assert!(msg.contains("restore.source.fromPolicy.asOf"), "{msg}");
    assert!(msg.contains("yesterday"), "{msg}");
    assert!(msg.contains("RFC3339"), "{msg}");
    assert!(msg.contains("2026-05-01T00:00:00Z"), "{msg}");

    // A valid RFC3339 instant (with offset) is accepted.
    let ok = restore_with(
        RestoreSource::FromPolicy(FromPolicy {
            name: "pg".into(),
            namespace: None,
            as_of: Some("2026-05-01T00:00:00+02:00".into()),
            offset: 1,
            source_path: None,
        }),
        None,
    );
    assert!(validate_restore(&ok).is_ok());
}

#[test]
fn restore_from_policy_source_path_is_shape_checked_like_the_identity_one() {
    // #443: the per-PVC override goes straight into the kopia identity, which
    // `resolve_identity` re-checks with `validate_source_path`. Admitting a value
    // the reconciler would then reject would park the restore with a confusing
    // "resolved sourcePath" error instead of a webhook rejection on the field the
    // user actually typed.
    use crate::restore::FromPolicy;
    let with = |p: Option<&str>| {
        restore_with(
            RestoreSource::FromPolicy(FromPolicy {
                name: "pg".into(),
                namespace: None,
                as_of: None,
                offset: 0,
                source_path: p.map(String::from),
            }),
            None,
        )
    };
    // Absent and ordinary values are fine.
    assert!(validate_restore(&with(None)).is_ok());
    assert!(validate_restore(&with(Some("/pvc/pgdata"))).is_ok());
    assert!(validate_restore(&with(Some("/pvc/billing/pgdata"))).is_ok());

    // Empty and control characters are not.
    for bad in ["", "/pvc/pg\ndata"] {
        let err = validate_restore(&with(Some(bad))).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("restore.source.fromPolicy.sourcePath"),
            "names the field: {msg}"
        );
    }
}

#[test]
fn restore_identity_snapshot_id_excludes_as_of_and_offset() {
    use crate::restore::IdentitySource;
    let base = IdentitySource {
        username: "u".into(),
        hostname: "h".into(),
        source_path: None,
        snapshot_id: Some("k1f1ec0a8".into()),
        as_of: None,
        offset: None,
    };
    let with_as_of = restore_with(
        RestoreSource::Identity(IdentitySource {
            as_of: Some("2026-05-01T00:00:00Z".into()),
            ..base.clone()
        }),
        Some(repo_ref(RepositoryKind::Repository, None)),
    );
    assert!(matches!(
        validate_restore(&with_as_of),
        Err(ValidationError::MutuallyExclusive { .. })
    ));
    let with_offset = restore_with(
        RestoreSource::Identity(IdentitySource {
            offset: Some(1),
            ..base.clone()
        }),
        Some(repo_ref(RepositoryKind::Repository, None)),
    );
    assert!(matches!(
        validate_restore(&with_offset),
        Err(ValidationError::MutuallyExclusive { .. })
    ));
    // An explicit offset: 0 is the "latest" default — not a conflict.
    let with_zero = restore_with(
        RestoreSource::Identity(IdentitySource {
            offset: Some(0),
            ..base
        }),
        Some(repo_ref(RepositoryKind::Repository, None)),
    );
    assert!(validate_restore(&with_zero).is_ok());
}

#[test]
fn restore_wait_timeout_must_parse_as_go_duration() {
    use crate::common::ObjectRef;
    use crate::restore::RestorePolicy;
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    spec.policy = Some(RestorePolicy {
        on_missing_snapshot: None,
        wait_timeout: Some("soon".into()),
        ..Default::default()
    });
    let err = validate_restore(&spec).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("restore.policy.waitTimeout"), "{msg}");
    assert!(msg.contains("5m"), "{msg}");

    spec.policy = Some(RestorePolicy {
        on_missing_snapshot: None,
        wait_timeout: Some("5m".into()),
        ..Default::default()
    });
    assert!(validate_restore(&spec).is_ok());
}

/// Build a restore spec whose `policy` is parsed the cluster's way from YAML.
fn restore_with_policy(policy_yaml: &str) -> crate::restore::RestoreSpec {
    use crate::common::ObjectRef;
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    spec.policy = Some(crate::testutil::from_yaml(policy_yaml));
    spec
}

#[test]
fn repository_retry_accepts_every_documented_shape() {
    for yaml in [
        "{}",
        "onRepositoryUnavailable: Retry",
        "onRepositoryUnavailable: Fail",
        "repositoryRetry: {}",
        "repositoryRetry: { maxAttempts: 5 }",
        "repositoryRetry: { within: 6h }",
        "repositoryRetry: { backoff: { initial: 30s, max: 10m } }",
        "repositoryRetry: { backoff: { initial: 10m } }",
        "onRepositoryUnavailable: Retry\nrepositoryRetry: { maxAttempts: 1, within: 90s }",
    ] {
        let spec = restore_with_policy(yaml);
        assert!(
            validate_restore(&spec).is_ok(),
            "{yaml}: {:?}",
            validate_restore(&spec)
        );
    }
}

#[test]
fn repository_retry_rejections_name_the_field_and_the_fix() {
    // (policy, field the message must name, text of the fix it must offer)
    let cases = [
        (
            "repositoryRetry: { maxAttempts: 0 }",
            "restore.policy.repositoryRetry.maxAttempts",
            "onRepositoryUnavailable: Fail",
        ),
        (
            "onRepositoryUnavailable: Fail\nrepositoryRetry: { maxAttempts: 3 }",
            "restore.policy.repositoryRetry",
            "remove repositoryRetry",
        ),
        (
            "repositoryRetry: { within: soon }",
            "repositoryRetry.within",
            "6h",
        ),
        (
            "repositoryRetry: { within: 0s }",
            "repositoryRetry.within",
            "greater than zero",
        ),
        (
            "repositoryRetry: { backoff: { initial: nope } }",
            "repositoryRetry.backoff.initial",
            "30s",
        ),
        (
            "repositoryRetry: { backoff: { max: \"0\" } }",
            "repositoryRetry.backoff.max",
            "greater than zero",
        ),
        (
            "repositoryRetry: { backoff: { initial: 20m, max: 5m } }",
            "repositoryRetry.backoff",
            "lower initial or raise max",
        ),
        // The default ceiling (10m) is what an unset `max` is compared against.
        (
            "repositoryRetry: { backoff: { initial: 1h } }",
            "repositoryRetry.backoff",
            "initial (1h) is longer than max (10m)",
        ),
    ];
    for (yaml, field, fix) in cases {
        let msg = validate_restore(&restore_with_policy(yaml))
            .unwrap_err()
            .to_string();
        assert!(msg.contains(field), "{yaml}: {msg}");
        assert!(msg.contains(fix), "{yaml}: {msg}");
    }
}
