use super::*;
use crate::error::IdentityError;

// --- identity-collision detection (ADR-0005 §6) -------------------------

#[test]
fn identity_collision_same_repo_same_identity_is_detected() {
    let existing = vec![ExistingIdentity {
        identity: "pg@billing:/pvc/data".into(),
        repo_key: "ClusterRepository/shared".into(),
        name: "billing/pg-a".into(),
    }];
    assert_eq!(
        detect_identity_collision(
            "pg@billing:/pvc/data",
            "ClusterRepository/shared",
            "billing/pg-b",
            &existing
        ),
        Some("billing/pg-a".to_string())
    );
}

#[test]
fn identity_collision_different_repo_is_allowed() {
    let existing = vec![ExistingIdentity {
        identity: "pg@billing:/pvc/data".into(),
        repo_key: "ClusterRepository/shared".into(),
        name: "billing/pg-a".into(),
    }];
    // Same identity but a different repository → no collision (separate history).
    assert_eq!(
        detect_identity_collision(
            "pg@billing:/pvc/data",
            "Repository/billing/nas",
            "billing/pg-b",
            &existing
        ),
        None
    );
}

#[test]
fn identity_collision_skips_self() {
    let existing = vec![ExistingIdentity {
        identity: "pg@billing:/pvc/data".into(),
        repo_key: "ClusterRepository/shared".into(),
        name: "billing/pg-a".into(),
    }];
    // A re-apply of the same object (same name) must not collide with itself.
    assert_eq!(
        detect_identity_collision(
            "pg@billing:/pvc/data",
            "ClusterRepository/shared",
            "billing/pg-a",
            &existing
        ),
        None
    );
}

#[test]
fn identity_collision_different_identity_is_allowed() {
    let existing = vec![ExistingIdentity {
        identity: "pg@billing:/pvc/data".into(),
        repo_key: "ClusterRepository/shared".into(),
        name: "billing/pg-a".into(),
    }];
    assert_eq!(
        detect_identity_collision(
            "redis@billing:/pvc/cache",
            "ClusterRepository/shared",
            "billing/redis",
            &existing
        ),
        None
    );
}

// --- identity shape validation ---

#[test]
fn identity_component_accepts_normal_values() {
    for v in [
        "postgres-data",
        "billing",
        "billing-postgres-data",
        "team.prod",
        "my_app",
        "a",
        "café", // unicode letters pass — shape-only, not a character class
    ] {
        assert!(
            validate_identity_component("f", v).is_ok(),
            "{v:?} should be accepted"
        );
    }
}

#[test]
fn identity_component_rejects_kopia_delimiters_and_blanks() {
    // The exact misparse/un-findability cases kopia's first-@/first-: parser hits.
    for (v, why) in [
        ("", "empty"),
        ("a@b", "@ delimiter"),
        ("ho:st", ": delimiter"),
        ("has space", "whitespace"),
        ("tab\there", "tab"),
        ("line\nbreak", "newline"),
        ("nul\0byte", "control char"),
    ] {
        let err = validate_identity_component("spec.identity.username", v).unwrap_err();
        assert!(
            matches!(
                err,
                ValidationError::Identity(IdentityError::IdentityComponentInvalid { .. })
            ),
            "{v:?} ({why}) should be rejected, got {err:?}"
        );
    }
    // Over the length cap.
    let long = "a".repeat(IDENTITY_MAX_LEN + 1);
    assert!(validate_identity_component("f", &long).is_err());
}

#[test]
fn source_path_is_lenient_but_rejects_empty_and_control() {
    // Spaces and ':' are fine in a path (only the first ':' is kopia's delimiter).
    assert!(validate_source_path("f", "/pvc/data").is_ok());
    assert!(validate_source_path("f", "/mnt/My Files").is_ok());
    assert!(validate_source_path("f", "/data:extra").is_ok());
    // Empty-when-set and control chars are not.
    assert!(validate_source_path("f", "").is_err());
    assert!(validate_source_path("f", "/data\nx").is_err());
}

// --- validate_cluster_name (identityDefaults.cluster, M1) ---

#[test]
fn cluster_name_accepts_valid_labels() {
    for v in [
        "east",
        "east-prod",
        "a",
        "a1",
        &"a".repeat(CLUSTER_NAME_MAX_LEN),
    ] {
        assert!(validate_cluster_name(v).is_ok(), "{v:?} should be accepted");
    }
    assert_eq!(CLUSTER_NAME_MAX_LEN, 32, "table below assumes this bound");
}

#[test]
fn cluster_name_rejects_over_length() {
    let too_long = "a".repeat(CLUSTER_NAME_MAX_LEN + 1);
    let err = validate_cluster_name(&too_long).unwrap_err();
    assert!(
        matches!(
            err,
            ValidationError::Identity(IdentityError::ClusterNameInvalid { .. })
        ),
        "{err:?}"
    );
}

#[test]
fn cluster_name_rejects_empty() {
    let err = validate_cluster_name("").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::ClusterNameInvalid { .. })
    ));
}

#[test]
fn cluster_name_rejects_uppercase() {
    let err = validate_cluster_name("East").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::ClusterNameInvalid { .. })
    ));
}

#[test]
fn cluster_name_rejects_leading_and_trailing_dash() {
    for v in ["-east", "east-"] {
        let err = validate_cluster_name(v).unwrap_err();
        assert!(
            matches!(
                err,
                ValidationError::Identity(IdentityError::ClusterNameInvalid { .. })
            ),
            "{v:?} should be rejected"
        );
    }
}

#[test]
fn cluster_name_rejects_dot_with_delimiter_message() {
    // The "no dots" message must explain the FIRST-dot-is-the-delimiter rule,
    // since that's what makes a dotted cluster name dangerous (classify_hostname
    // would silently disagree with intent rather than error).
    let err = validate_cluster_name("ea.st").unwrap_err();
    match &err {
        ValidationError::Identity(IdentityError::ClusterNameInvalid { reason, .. }) => {
            assert!(
                reason.contains("delimiter"),
                "message should explain the namespace/cluster delimiter rule: {reason}"
            );
        }
        other => panic!("expected ClusterNameInvalid, got {other:?}"),
    }
}

#[test]
fn cluster_repository_rejects_bad_cluster_name() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::IdentityDefaults;
    use crate::common::{Encryption, SecretKeyRef};
    let spec = ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        }),
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(true),
        identity_defaults: Some(IdentityDefaults {
            cluster: Some("East".into()), // uppercase — invalid RFC 1123 label
            hostname_expr: None,
            username_expr: None,
        }),
        maintenance: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
        credential_projection: None,
        execution: None,
    };
    let errs = validate_cluster_repository(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Identity(IdentityError::ClusterNameInvalid { .. })
        )),
        "{errs:?}"
    );
}

#[test]
fn repository_rejects_bad_cluster_name() {
    // M5: `RepositorySpec.identityDefaults.cluster` is validated exactly like
    // `ClusterRepositorySpec`'s field of the same name.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
identityDefaults:
  cluster: East
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Identity(IdentityError::ClusterNameInvalid { .. })
        )),
        "{errs:?}"
    );
}

#[test]
fn repository_rejects_bad_identity_expr() {
    // M5: `RepositorySpec.identityDefaults.{hostnameExpr,usernameExpr}` are
    // validated exactly like `ClusterRepositorySpec`'s fields of the same name.
    // `namspace` is an out-of-scope typo → rejected at admission (ADR-0004 §5),
    // mirroring `cluster_repository_rejects_bad_identity_expr`.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
         encryption: { passwordSecretRef: { name: creds } }\n\
         identityDefaults:\n  hostnameExpr: namspace\n",
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Identity(IdentityError::IdentityExprEval { .. })
        )),
        "{errs:?}"
    );
}

#[test]
fn backup_config_rejects_bad_identity_override_and_path() {
    let mut spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: data } } ]\n",
    );
    spec.identity = Some(Identity {
        username: Some("bad@user".into()),
        hostname: Some("ok-host".into()),
    });
    spec.sources[0].source_path_override = Some("/data\nx".into());
    let errs = validate_backup_config(&spec);
    assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::Identity(IdentityError::IdentityComponentInvalid { field, .. }) if field == "spec.identity.username")),
            "{errs:?}"
        );
    assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::Identity(IdentityError::IdentitySourcePathInvalid { field, .. }) if field == "spec.sources[0].sourcePathOverride")),
            "{errs:?}"
        );
}

// --- fork-on-edit detectors ---

#[test]
fn identity_fork_only_when_history_change_and_unacked() {
    assert!(detect_identity_fork("pg@a", "pg@b", true, false).is_some());
    assert!(detect_identity_fork("pg@a", "pg@b", false, false).is_none()); // no history
    assert!(detect_identity_fork("pg@a", "pg@b", true, true).is_none()); // acked
    assert!(detect_identity_fork("pg@a", "pg@a", true, false).is_none()); // no change
}

#[test]
fn source_path_fork_matches_by_pvc_name() {
    let mk = |path_override: Option<&str>| -> SnapshotPolicySpec {
        let mut s: SnapshotPolicySpec = crate::testutil::from_yaml(
            "repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: data } } ]\n",
        );
        s.sources[0].source_path_override = path_override.map(String::from);
        s
    };
    // Default /pvc/data → explicit /data on the SAME pvc, with history, no ack → fork.
    let old = mk(None);
    let new = mk(Some("/data"));
    assert!(detect_source_path_fork(&old, &new, true, false).is_some());
    // Acked → allowed.
    assert!(detect_source_path_fork(&old, &new, true, true).is_none());
    // No history → allowed.
    assert!(detect_source_path_fork(&old, &new, false, false).is_none());
    // Same effective path (both default) → allowed.
    assert!(detect_source_path_fork(&mk(None), &mk(None), true, false).is_none());
}

// --- repository identityDefaults edit guard ---

#[test]
fn repository_identity_change_decision_table() {
    use crate::common::IdentityDefaults;

    let east = IdentityDefaults {
        cluster: Some("east".into()),
        hostname_expr: None,
        username_expr: None,
    };
    let west = IdentityDefaults {
        cluster: Some("west".into()),
        hostname_expr: None,
        username_expr: None,
    };
    let consumers = vec!["billing/pg".to_string()];

    // No change ⇒ None, regardless of consumers/ack.
    assert!(
        detect_repository_identity_change(Some(&east), Some(&east), false, &consumers).is_none()
    );
    assert!(detect_repository_identity_change(None, None, false, &consumers).is_none());

    // Change + no consumers with history ⇒ None (nothing to orphan).
    assert!(detect_repository_identity_change(Some(&east), Some(&west), false, &[]).is_none());

    // Change + consumers + not acked ⇒ Some, naming the consumer.
    let err = detect_repository_identity_change(Some(&east), Some(&west), false, &consumers);
    assert!(
        matches!(&err, Some(ValidationError::Identity(IdentityError::RepositoryIdentityWouldFork { consumers: c })) if c == &consumers),
        "{err:?}"
    );

    // Acked ⇒ None even with consumers.
    assert!(
        detect_repository_identity_change(Some(&east), Some(&west), true, &consumers).is_none()
    );

    // Going from `None` (no identityDefaults at all) to `Some` is a change too.
    assert!(detect_repository_identity_change(None, Some(&west), false, &consumers).is_some());

    // Each of cluster/hostnameExpr/usernameExpr individually triggers.
    let base = IdentityDefaults {
        cluster: Some("east".into()),
        hostname_expr: Some("namespace".into()),
        username_expr: Some("'svc'".into()),
    };
    let cluster_changed = IdentityDefaults {
        cluster: Some("west".into()),
        ..base.clone()
    };
    let hostname_changed = IdentityDefaults {
        hostname_expr: Some("namespace + '.' + cluster".into()),
        ..base.clone()
    };
    let username_changed = IdentityDefaults {
        username_expr: Some("'other'".into()),
        ..base.clone()
    };
    assert!(
        detect_repository_identity_change(Some(&base), Some(&cluster_changed), false, &consumers)
            .is_some()
    );
    assert!(
        detect_repository_identity_change(Some(&base), Some(&hostname_changed), false, &consumers)
            .is_some()
    );
    assert!(
        detect_repository_identity_change(Some(&base), Some(&username_changed), false, &consumers)
            .is_some()
    );
}
