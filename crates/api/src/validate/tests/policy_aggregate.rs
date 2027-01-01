use super::*;
use crate::error::{PolicyError, RepositoryError};

// --- validate_repository_no_inline_retention ---

#[test]
fn repository_inline_retention_hook_passes_today() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{Encryption, SecretKeyRef};
    let spec = RepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: None,
                key: None,
            },
        }),
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        identity_defaults: None,
        server: None,
        maintenance: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
    };
    assert!(validate_repository_no_inline_retention(&spec).is_ok());
}

// --- aggregate validators ---

#[test]
fn backup_config_aggregate_collects_multiple_errors() {
    let spec = SnapshotPolicySpec {
        repository: Some(repo_ref(
            RepositoryKind::ClusterRepository,
            Some("forbidden"),
        )),
        repositories: vec![],
        identity: Some(Identity::default()),
        sources: vec![], // missing required
        copy_method: Default::default(),
        volume_snapshot_class_name: None,
        staging: None,
        group_by: None,
        retention: None,
        default_deletion_policy: None,
        compression: None,
        files: None,
        extra_args: vec![],
        kopia_args: None,
        error_handling: None,
        upload: None,
        verification: None,
        preflight: None,
        suspend: false,
        hooks: None,
        mover: None,
        credential_projection: None,
        deletion: None,
        adoption: None,
        readiness: None,
        trigger: None,
    };
    let errs = validate_backup_config(&spec);
    // Both: ClusterRepo namespace forbidden + missing sources.
    assert_eq!(errs.len(), 2);
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::Repository(RepositoryError::ClusterRepoNamespaceForbidden { .. })
    )));
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::MissingRequiredField { .. }))
    );
}

/// Build a policy spec via the cluster's parse path (YAML → JSON value →
/// typed) with an arbitrary repository surface, for the exactly-one-of /
/// multi-repository admission matrix below.
fn policy_spec_yaml(repo_surface: &str, extra: &str) -> SnapshotPolicySpec {
    let yaml = format!("{repo_surface}sources: [ {{ pvc: {{ name: d }} }} ]\n{extra}");
    let value: serde_json::Value = serde_saphyr::from_str(&yaml).unwrap();
    serde_json::from_value(value).unwrap()
}

#[test]
fn policy_repository_exactly_one_matrix() {
    // Single-repo: accepted unchanged (no repository-surface errors at all).
    let single = policy_spec_yaml("repository: { kind: Repository, name: r }\n", "");
    assert!(validate_backup_config(&single).is_empty());

    // Neither: the shared validator mirrors the CEL rule (covers objects
    // stored before the CRD carried it).
    let neither = policy_spec_yaml("", "");
    let errs = validate_backup_config(&neither);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Policy(PolicyError::PolicyRepositoryExactlyOne { got: "neither" })
        )),
        "{errs:?}"
    );

    // Both: refused as ambiguous.
    let both = policy_spec_yaml(
        "repository: { name: r }\nrepositories: [ { name: a } ]\n",
        "",
    );
    let errs = validate_backup_config(&both);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Policy(PolicyError::PolicyRepositoryExactlyOne { got: "both" })
        )),
        "{errs:?}"
    );
}

#[test]
fn policy_repositories_well_formed_multi_repo_is_accepted() {
    // The M7 feature gate is LIFTED (M11): a well-formed multi-repo spec —
    // distinct entries, no hooks — is admitted with no errors at all. This is
    // the e2e-visible admission contract for multi-repository fan-out.
    let multi = policy_spec_yaml("repositories: [ { name: a }, { name: b } ]\n", "");
    assert_eq!(validate_backup_config(&multi), vec![]);

    // A single-entry `repositories:` list is equally legal (the exactly-one-of
    // rule is about which FIELD is set, not the entry count).
    let one_entry = policy_spec_yaml("repositories: [ { name: a } ]\n", "");
    assert_eq!(validate_backup_config(&one_entry), vec![]);

    // The single-repo-only accessor still refuses multi loudly, with a message
    // that points at per-child/per-operation repository selection.
    let msg = PolicyError::PolicySingleRepositoryRequired.to_string();
    assert!(msg.contains("spec.repositories"), "{msg}");
    assert!(msg.contains("spec.repository"), "{msg}");
}

#[test]
fn policy_repositories_duplicate_key_is_refused() {
    // Same normalized key twice (kind defaults to Repository; both entries
    // leave namespace unset → identical repo_key under the "" sentinel).
    let dup = policy_spec_yaml(
        "repositories: [ { name: a }, { name: b }, { name: a } ]\n",
        "",
    );
    let errs = validate_backup_config(&dup);
    let dup_err = errs
        .iter()
        .find_map(|e| match e {
            ValidationError::Policy(PolicyError::PolicyRepositoriesDuplicate {
                key,
                first,
                second,
            }) => Some((key.clone(), *first, *second)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected PolicyRepositoriesDuplicate, got {errs:?}"));
    assert_eq!(dup_err, ("Repository//a".to_string(), 0, 2));

    // Same name under DIFFERENT kinds is NOT a duplicate (distinct keys).
    let distinct = policy_spec_yaml(
        "repositories: [ { name: a }, { kind: ClusterRepository, name: a } ]\n",
        "",
    );
    assert!(!validate_backup_config(&distinct).iter().any(|e| matches!(
        e,
        ValidationError::Policy(PolicyError::PolicyRepositoriesDuplicate { .. })
    )));
}

#[test]
fn policy_hooks_with_repositories_is_refused() {
    // Added alongside the gate so lifting it can't forget the quiesce-contract
    // refusal: hooks quiesce ONE capture, N concurrent children void that.
    let hooked = policy_spec_yaml(
        "repositories: [ { name: a }, { name: b } ]\n",
        "hooks:\n  beforeSnapshot:\n    - workloadExec:\n        podSelector: { matchLabels: { app: pg } }\n        command: [\"true\"]\n",
    );
    let errs = validate_backup_config(&hooked);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Policy(PolicyError::PolicyHooksWithRepositories)
        )),
        "{errs:?}"
    );
    // The refusal points at the supported alternative.
    let msg = PolicyError::PolicyHooksWithRepositories.to_string();
    assert!(msg.contains("SnapshotReplication"), "{msg}");

    // Hooks with a SINGLE repository stay perfectly legal.
    let single_hooked = policy_spec_yaml(
        "repository: { name: r }\n",
        "hooks:\n  beforeSnapshot:\n    - workloadExec:\n        podSelector: { matchLabels: { app: pg } }\n        command: [\"true\"]\n",
    );
    assert!(validate_backup_config(&single_hooked).is_empty());
}

#[test]
fn policy_repositories_each_ref_is_shape_validated() {
    // Per-ref shape validity runs over the tolerant iterator: a
    // ClusterRepository entry with a namespace is refused per-entry.
    let bad = policy_spec_yaml(
        "repositories: [ { kind: ClusterRepository, name: a, namespace: x } ]\n",
        "",
    );
    let errs = validate_backup_config(&bad);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ClusterRepoNamespaceForbidden { .. })
        )),
        "{errs:?}"
    );
}

#[test]
fn backup_config_valid_spec_has_no_errors() {
    use crate::snapshot_policy::{PvcSource, Source};
    let spec = SnapshotPolicySpec {
        repository: Some(repo_ref(RepositoryKind::Repository, Some("backups"))),
        repositories: vec![],
        identity: None,
        sources: vec![Source {
            pvc: Some(PvcSource {
                name: "data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        }],
        copy_method: Default::default(),
        volume_snapshot_class_name: None,
        staging: None,
        group_by: None,
        retention: None,
        default_deletion_policy: None,
        compression: None,
        files: None,
        extra_args: vec![],
        kopia_args: None,
        error_handling: None,
        upload: None,
        verification: None,
        preflight: None,
        suspend: false,
        hooks: None,
        mover: None,
        credential_projection: None,
        deletion: None,
        adoption: None,
        readiness: None,
        trigger: None,
    };
    assert!(validate_backup_config(&spec).is_empty());
}

// --- retention keeps-nothing data-loss guard ---

#[test]
fn retention_keeps_nothing_detects_empty_and_all_zero() {
    assert!(retention_keeps_nothing(&Retention::default()));
    assert!(retention_keeps_nothing(&Retention {
        keep_latest: Some(0),
        keep_daily: Some(0),
        ..Default::default()
    }));
    assert!(!retention_keeps_nothing(&Retention {
        keep_latest: Some(1),
        ..Default::default()
    }));
    assert!(!retention_keeps_nothing(&Retention {
        keep_daily: Some(7),
        ..Default::default()
    }));
}

#[test]
fn backup_config_rejects_keeps_nothing_retention_but_not_absent() {
    // Some(empty retention) → rejected (would prune everything).
    let mut spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             retention: {}\n",
    );
    let errs = validate_backup_config(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. } if field == "spec.retention"
        )),
        "an empty retention must be rejected as data-loss: {errs:?}"
    );

    // retention: None → NOT flagged (means "don't prune").
    spec.retention = None;
    let errs = validate_backup_config(&spec);
    assert!(
        !errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. } if field == "spec.retention"
        )),
        "absent retention is the safe no-prune case and must not be flagged: {errs:?}"
    );
}
