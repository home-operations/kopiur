use super::*;
use crate::error::SeedError;

#[test]
fn a_plain_blob_and_migrate_seed_are_accepted() {
    // The two shapes the docs teach must pass unchanged; every rule below is a
    // deviation from one of these.
    assert!(validate_repository(&repo_with_seed(BLOB_SEED)).is_empty());
    assert!(validate_repository(&repo_with_seed(MIGRATE_SEED)).is_empty());
    // Same two shapes on the cluster-scoped kind. The blob source's Secret
    // carries NO namespace — a ClusterRepository resolves it in the operator
    // namespace, and pinning one is the cluster arm's rejection.
    assert!(validate_cluster_repository(&cluster_repo_with_seed(BLOB_SEED)).is_empty());
    assert!(validate_cluster_repository(&cluster_repo_with_seed(MIGRATE_SEED)).is_empty());
}

#[test]
fn seed_on_a_bare_path_filesystem_repository_is_rejected() {
    // Seeding runs in a mover Job; a bare path is the one backend the
    // CONTROLLER connects to in-process, so nothing would be mounted at it.
    let spec: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s } }
seed:
  from:
    repository: { kind: ClusterRepository, name: offsite }
"#,
    );
    let errs = validate_repository(&spec);
    let e = errs
        .iter()
        .find(|e| {
            matches!(
                e,
                ValidationError::Seed(SeedError::SeedRequiresMountableRepository { .. })
            )
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("\"/repo\""), "{msg}");
    assert!(msg.contains("backend.filesystem.volume"), "{msg}");
}

#[test]
fn a_bare_path_filesystem_seed_source_is_rejected() {
    let errs = validate_repository(&repo_with_seed(
        "  from:\n    backend: { filesystem: { path: /mirror } }\n",
    ));
    let e = errs
        .iter()
        .find(|e| {
            matches!(
                e,
                ValidationError::Seed(SeedError::SeedSourceRequiresMountableBackend { .. })
            )
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("\"/mirror\""), "{msg}");
    assert!(msg.contains("`volume`"), "{msg}");
}

#[test]
fn seed_on_a_read_only_repository_is_rejected() {
    let mut spec = repo_with_seed(MIGRATE_SEED);
    spec.mode = RepositoryMode::ReadOnly;
    let errs = validate_repository(&spec);
    let e = errs
        .iter()
        .find(|e| {
            matches!(
                e,
                ValidationError::Seed(SeedError::SeedOnReadOnlyRepository)
            )
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("ReadOnly"), "{msg}");
    assert!(msg.contains("mode: ReadWrite"), "{msg}");
}

#[test]
fn blob_seed_with_explicit_create_format_knobs_is_rejected() {
    // `sync-to` copies the mirror's repository-format blob verbatim, so these
    // would be inert — and kopiur does not ship inert fields.
    let mut spec = repo_with_seed(BLOB_SEED);
    spec.create = Some(crate::common::CreateBehavior {
        enabled: true,
        encryption: Some("AES256-GCM-HMAC-SHA256".into()),
        splitter: Some("DYNAMIC-4M-BUZHASH".into()),
        hash: None,
        ecc: None,
    });
    let errs = validate_repository(&spec);
    let e = errs
        .iter()
        .find(|e| {
            matches!(
                e,
                ValidationError::Seed(SeedError::SeedCreateOptionsInert { .. })
            )
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("create.splitter"), "{msg}");
    assert!(msg.contains("create.encryption"), "{msg}");
    assert!(
        !msg.contains("create.hash"),
        "unset knobs must not be named: {msg}"
    );
    assert!(msg.contains("spec.seed.from.repository"), "{msg}");

    // `create.enabled` alone stays legal: a seed-armed bootstrap never falls
    // back to `create`, so the flag keeps its ordinary meaning afterwards.
    spec.create = Some(crate::common::CreateBehavior {
        enabled: true,
        encryption: None,
        splitter: None,
        hash: None,
        ecc: None,
    });
    assert!(validate_repository(&spec).is_empty());
    // ...and migrate mode declares the local format itself, so the knobs apply.
    let mut migrate = repo_with_seed(MIGRATE_SEED);
    migrate.create = Some(crate::common::CreateBehavior {
        enabled: true,
        encryption: None,
        splitter: Some("DYNAMIC-4M-BUZHASH".into()),
        hash: None,
        ecc: None,
    });
    assert!(validate_repository(&migrate).is_empty());
}

#[test]
fn mode_specific_seed_tuning_must_match_its_source() {
    // `sync` tunes the blob copy; pairing it with a repository source would
    // silently ignore it.
    let errs = validate_repository(&repo_with_seed(&format!(
        "{MIGRATE_SEED}  sync: {{ parallel: 8 }}\n"
    )));
    let e = errs
        .iter()
        .find(|e| {
            matches!(e, ValidationError::Seed(SeedError::SeedTuningNotApplicable { field, .. }) if field == "sync")
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("`backend`"), "{msg}");
    assert!(msg.contains("`repository`"), "{msg}");

    // ...and the mirror image: `migrate` + `credentialProjection` on a blob seed.
    let errs = validate_repository(&repo_with_seed(&format!(
        "{BLOB_SEED}  migrate: {{ parallel: 2 }}\n  credentialProjection: {{ enabled: true }}\n"
    )));
    for field in ["migrate", "credentialProjection"] {
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::Seed(SeedError::SeedTuningNotApplicable { field: f, .. }) if f == field
            )),
            "expected {field} to be refused: {errs:?}"
        );
    }

    // An explicitly-disabled projection requests nothing and stays legal, so a
    // GitOps template may emit the block unconditionally.
    assert!(
        validate_repository(&repo_with_seed(&format!(
            "{BLOB_SEED}  credentialProjection: {{ enabled: false }}\n"
        )))
        .is_empty()
    );
}

#[test]
fn a_blob_seed_from_this_repositorys_own_storage_is_rejected() {
    let errs = validate_repository(&repo_with_seed(
        r#"  from:
    backend:
      s3:
        bucket: live
        endpoint: s3.local
        auth: { secretRef: { name: live-creds } }
"#,
    ));
    let e = errs
        .iter()
        .find(|e| {
            matches!(
                e,
                ValidationError::Seed(SeedError::SeedSourceSameAsRepository { .. })
            )
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    assert!(e.to_string().contains("seeded from itself"), "{e}");
}

#[test]
fn two_filesystem_seed_sides_sharing_one_in_pod_path_are_rejected() {
    // Two volumeMounts at one mountPath is an invalid pod spec — catch it at
    // admission instead of at Job-create time.
    let spec: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend: { filesystem: { path: /repo, volume: { pvc: { name: live } } } }
encryption: { passwordSecretRef: { name: s } }
seed:
  from:
    backend: { filesystem: { path: /repo, volume: { pvc: { name: mirror } } } }
"#,
    );
    let errs = validate_repository(&spec);
    let e = errs
        .iter()
        .find(|e| {
            matches!(
                e,
                ValidationError::Seed(SeedError::SeedMountPathCollision { .. })
            )
        })
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("\"/repo\""), "{msg}");
    assert!(msg.contains("not where the data lives"), "{msg}");
}
