use super::*;
use crate::error::{RepositoryError, SeedError};

#[test]
fn a_cluster_repository_seed_secret_must_not_pin_a_namespace() {
    // A ClusterRepository's movers resolve credentials in the operator's own
    // namespace, which a cluster-scoped spec cannot name.
    let errs = validate_cluster_repository(&cluster_repo_with_seed(
        r#"  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { secretRef: { name: mirror-creds, namespace: elsewhere } }
"#,
    ));
    let e = errs
        .iter()
        .find(|e| {
            matches!(
                e,
                ValidationError::Seed(SeedError::SeedSourceSecretNamespaceForbidden { .. })
            )
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("\"elsewhere\""), "{msg}");
    assert!(msg.contains("operator's namespace"), "{msg}");
    // The fix text must name the field that actually decides the namespace: the
    // bootstrap Job runs where `encryption.passwordSecretRef` resolves, which is
    // the operator's namespace ONLY when that ref pins none. Telling the user
    // "put it in the operator namespace" is the wrong instruction for a
    // ClusterRepository that pins one (#380).
    assert!(msg.contains("encryption.passwordSecretRef"), "{msg}");

    // The namespaced arm is the OPPOSITE rule and must not fire here.
    assert!(
        !errs.iter().any(|e| matches!(
            e,
            ValidationError::Seed(SeedError::SeedSourceSecretNamespaceMismatch { .. })
        )),
        "{errs:?}"
    );
}

#[test]
fn a_namespaced_seed_secret_must_be_co_resident() {
    // Spec-only validation cannot know the CR's namespace, so the rule lives in
    // its own helper the webhook calls with `req.namespace`.
    let same = repo_with_seed(BLOB_SEED);
    assert!(validate_seed_secret_namespace(same.seed.as_ref(), "backups").is_ok());

    let elsewhere = repo_with_seed(
        r#"  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { secretRef: { name: mirror-creds, namespace: elsewhere } }
"#,
    );
    let err = validate_seed_secret_namespace(elsewhere.seed.as_ref(), "backups")
        .expect_err("a cross-namespace seed Secret is unreadable from the Job");
    assert_eq!(
        err,
        ValidationError::Seed(SeedError::SeedSourceSecretNamespaceMismatch {
            secret: "mirror-creds".to_string(),
            namespace: "elsewhere".to_string(),
            repository_namespace: "backups".to_string(),
        })
    );
    let msg = err.to_string();
    assert!(msg.contains("can only read Secrets there"), "{msg}");
    assert!(msg.contains("\"backups\""), "{msg}");

    // Migrate mode carries no backend Secret, so the rule is a no-op there.
    let migrate = repo_with_seed(MIGRATE_SEED);
    assert!(validate_seed_secret_namespace(migrate.seed.as_ref(), "backups").is_ok());
    assert!(validate_seed_secret_namespace(None, "backups").is_ok());
}

#[test]
fn a_migrate_seed_pointing_at_itself_is_rejected() {
    let itself = repo_with_seed("  from:\n    repository: { name: nas }\n");
    let err = validate_seed_not_self(
        itself.seed.as_ref(),
        RepositoryKind::Repository,
        "nas",
        "backups",
    )
    .expect_err("a repository cannot seed from itself");
    assert!(err.to_string().contains("seeded from itself"), "{err}");

    // The same reference spelled with an explicit namespace is still itself.
    let spelled = repo_with_seed("  from:\n    repository: { name: nas, namespace: backups }\n");
    assert!(
        validate_seed_not_self(
            spelled.seed.as_ref(),
            RepositoryKind::Repository,
            "nas",
            "backups"
        )
        .is_err()
    );
    // A same-named repository in ANOTHER namespace is a legitimate source.
    let other_ns = repo_with_seed("  from:\n    repository: { name: nas, namespace: dr }\n");
    assert!(
        validate_seed_not_self(
            other_ns.seed.as_ref(),
            RepositoryKind::Repository,
            "nas",
            "backups"
        )
        .is_ok()
    );
    // A same-named ClusterRepository is a DIFFERENT object, not itself.
    let cluster =
        repo_with_seed("  from:\n    repository: { kind: ClusterRepository, name: nas }\n");
    assert!(
        validate_seed_not_self(
            cluster.seed.as_ref(),
            RepositoryKind::Repository,
            "nas",
            "backups"
        )
        .is_ok()
    );
    // Blob mode has no reference to compare.
    assert!(
        validate_seed_not_self(
            repo_with_seed(BLOB_SEED).seed.as_ref(),
            RepositoryKind::Repository,
            "nas",
            "backups"
        )
        .is_ok()
    );
}

#[test]
fn seed_numeric_knobs_and_failure_policy_must_be_positive() {
    let errs = validate_repository(&repo_with_seed(&format!(
        "{BLOB_SEED}  sync: {{ parallel: 0, maxDownloadSpeedBytesPerSecond: 0 }}\n  failurePolicy: {{ activeDeadlineSeconds: 0 }}\n"
    )));
    for field in [
        "spec.seed.sync.parallel",
        "spec.seed.sync.maxDownloadSpeedBytesPerSecond",
        "Repository spec.seed failurePolicy.activeDeadlineSeconds",
    ] {
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field: f, .. } if f == field
            )),
            "expected {field} to be refused: {errs:?}"
        );
    }
    let errs = validate_repository(&repo_with_seed(&format!(
        "{MIGRATE_SEED}  migrate: {{ parallel: 0 }}\n"
    )));
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field == "spec.seed.migrate.parallel"
        )),
        "{errs:?}"
    );
}

#[test]
fn a_seed_migrate_throttle_is_rejected_per_side_and_names_the_knob() {
    // #374: a cap is a positive rate on either side. Both sides are checked
    // independently and the message names the side, because "source" is the
    // REPLICA and "destination" is this repository — mixing them up is the
    // likely authoring mistake, and a message that only named the knob would
    // not help at all.
    let errs = validate_repository(&repo_with_seed(&format!(
        "{MIGRATE_SEED}  migrate:\n    throttle:\n      source: {{ downloadBytesPerSecond: 0 }}\n      \
         destination: {{ uploadBytesPerSecond: -1, writeOpsPerSecond: 0 }}\n"
    )));
    let fields: Vec<String> = errs
        .iter()
        .filter_map(|e| match e {
            ValidationError::InvalidFieldValue { field, .. } => Some(field.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            "spec.seed.migrate.throttle.source.downloadBytesPerSecond",
            "spec.seed.migrate.throttle.destination.uploadBytesPerSecond",
            "spec.seed.migrate.throttle.destination.writeOpsPerSecond",
        ],
        "every offending knob is named, source side first: {errs:?}"
    );

    // 1 is the smallest accepted rate, unset knobs are always fine, and an
    // empty block constrains nothing (both sides inherit their repository's
    // moverDefaults).
    assert!(
        validate_repository(&repo_with_seed(&format!(
            "{MIGRATE_SEED}  migrate:\n    throttle:\n      source: {{ downloadBytesPerSecond: 1 }}\n      \
             destination: {{ uploadBytesPerSecond: 1, readOpsPerSecond: 1, writeOpsPerSecond: 1 }}\n"
        )))
        .is_empty()
    );
    assert!(
        validate_repository(&repo_with_seed(&format!(
            "{MIGRATE_SEED}  migrate: {{ throttle: {{}} }}\n"
        )))
        .is_empty()
    );

    // A throttle on a BLOB seed is refused as an inert field by the existing
    // mode-pairing rule — `migrate` belongs to `from.repository`, throttle and
    // all — rather than silently doing nothing.
    let errs = validate_repository(&repo_with_seed(&format!(
        "{BLOB_SEED}  migrate: {{ throttle: {{ source: {{ downloadBytesPerSecond: 1 }} }} }}\n"
    )));
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Seed(SeedError::SeedTuningNotApplicable { field, .. }) if field == "migrate"
        )),
        "{errs:?}"
    );
}

#[test]
fn a_cluster_repository_seed_ref_must_not_carry_a_namespace() {
    // `validate_repository_ref`'s existing rule reaches the seed source too.
    let errs = validate_repository(&repo_with_seed(
        "  from:\n    repository: { kind: ClusterRepository, name: offsite, namespace: oops }\n",
    ));
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ClusterRepoNamespaceForbidden { .. })
        )),
        "{errs:?}"
    );
}

#[test]
fn a_blob_seed_mixing_workload_identity_with_static_keys_is_rejected() {
    // One seeding pod carries both credential sets, so the replication rule
    // applies verbatim: the ambient AWS chain would pick up the static side's
    // env and authenticate as the wrong identity.
    let errs = validate_repository(&repo_with_seed(
        r#"  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { workloadIdentity: { serviceAccountName: seeder } }
"#,
    ));
    let e = errs
        .iter()
        .find(|e| matches!(e, ValidationError::InvalidFieldValue { .. }))
        .unwrap_or_else(|| panic!("{errs:?}"));
    // `validate_replication_auth` decides this verbatim (it is the same one-pod
    // constraint), but the seed call site passes `AuthPairKind::Seed`, so the
    // rejection names a field the author actually wrote and the Job that
    // actually runs. Pinned so a later edit to that shared validator cannot
    // silently stop covering seeding, and cannot regress to replication wording.
    let ValidationError::InvalidFieldValue { field, reason } = e else {
        unreachable!()
    };
    assert_eq!(field, "seed.from.backend auth");
    assert!(
        reason.contains("cannot mix workloadIdentity with a static credential Secret"),
        "{reason}"
    );
    assert!(
        reason.contains("use workloadIdentity on both sides"),
        "{reason}"
    );
    let msg = e.to_string();
    assert!(msg.contains("the seeding mover would"), "{msg}");
    assert!(
        !msg.contains("replication") && !msg.contains("destination"),
        "a repository bootstrap must not blame a replication mover or a \
         `destination` field the author never wrote: {msg}"
    );
}

#[test]
fn a_blob_seed_whose_two_sides_federate_as_different_service_accounts_is_rejected() {
    // The other `AuthPairKind::Seed` arm. The repository's own backend and the
    // seed source both federate, but as different ServiceAccounts — one pod
    // runs as exactly one. Argument order matters here: the seed call site
    // passes (repository, seed source), so the message must name them in that
    // order rather than "source"/"destination".
    let errs = validate_repository(&crate::testutil::from_yaml::<RepositorySpec>(
        r#"
backend:
  s3:
    bucket: primary
    endpoint: s3.example
    auth: { workloadIdentity: { serviceAccountName: repo-sa } }
encryption: { passwordSecretRef: { name: s } }
seed:
  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { workloadIdentity: { serviceAccountName: seed-sa } }
"#,
    ));
    let e = errs
        .iter()
        .find(|e| matches!(e, ValidationError::InvalidFieldValue { .. }))
        .unwrap_or_else(|| panic!("{errs:?}"));
    let ValidationError::InvalidFieldValue { field, reason } = e else {
        unreachable!()
    };
    assert_eq!(
        field,
        "seed.from.backend auth.workloadIdentity.serviceAccountName"
    );
    assert!(
        reason.contains("this repository uses \"repo-sa\"")
            && reason.contains("the seed source uses \"seed-sa\""),
        "{reason}"
    );
    assert!(reason.contains("the seeding mover runs as one"), "{reason}");
}

#[test]
fn every_seed_rejection_message_is_free_of_wrapped_whitespace() {
    // A `#[error]` literal split across source lines WITHOUT a trailing `\`
    // keeps the newline and the source indentation, so the rendered admission
    // message arrives with a run of ~10 spaces in the middle of a sentence.
    // That shipped once; this pins every seed message against it.
    let bad_repo = crate::testutil::from_yaml::<RepositorySpec>(
        r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s } }
mode: ReadOnly
seed:
  from:
    backend: { filesystem: { path: /repo } }
  migrate: { parallel: 1 }
create: { enabled: true, splitter: FIXED-4M, hash: BLAKE2B-256, encryption: AES256-GCM-HMAC-SHA256 }
"#,
    );
    let mut msgs: Vec<String> = validate_repository(&bad_repo)
        .iter()
        .map(ToString::to_string)
        .collect();
    msgs.push(
        validate_seed_secret_namespace(
            repo_with_seed(
                r#"  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { secretRef: { name: mirror-creds, namespace: elsewhere } }
"#,
            )
            .seed
            .as_ref(),
            "backups",
        )
        .expect_err("cross-namespace seed Secret")
        .to_string(),
    );
    msgs.push(
        validate_seed_not_self(
            repo_with_seed("  from:\n    repository: { name: nas }\n")
                .seed
                .as_ref(),
            RepositoryKind::Repository,
            "nas",
            "backups",
        )
        .expect_err("self-reference")
        .to_string(),
    );
    msgs.push(
        validate_cluster_repository(&cluster_repo_with_seed(
            r#"  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { secretRef: { name: mirror-creds, namespace: elsewhere } }
"#,
        ))
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" | "),
    );

    let seen: Vec<&String> = msgs.iter().filter(|m| m.contains("seed")).collect();
    assert!(
        seen.len() >= 8,
        "expected the fixture to trip most seed rules, got {}: {seen:#?}",
        seen.len()
    );
    for msg in &seen {
        assert!(
            !msg.contains("   "),
            "rendered message carries wrapped source whitespace: {msg}"
        );
    }
}

#[test]
fn absent_seed_adds_no_errors_on_either_kind() {
    // The block is entirely opt-in: every existing repository must keep
    // validating exactly as before.
    let spec: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend: { s3: { bucket: live } }
encryption: { passwordSecretRef: { name: s } }
"#,
    );
    assert!(validate_repository(&spec).is_empty());
    assert!(
        validate_repository_seed(
            None,
            &spec.backend,
            RepositoryMode::ReadOnly,
            None,
            RepositoryKind::Repository,
        )
        .is_empty()
    );
}
