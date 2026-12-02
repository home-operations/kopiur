use super::*;

// --- repository_warnings (inline-NFS fsGroup footgun) ---

#[test]
fn nfs_repo_without_write_identity_warns_about_fsgroup() {
    // An inline-NFS filesystem repo that relies only on the default/fsGroup
    // identity gets the actionable warning (it would fail at runtime: fsGroup
    // is a no-op on NFS).
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
    volume:
      nfs:
        server: nas.lan
        path: /export/kopia
encryption:
  passwordSecretRef:
    name: creds
moverDefaults:
  podSecurityContext:
    fsGroup: 3001
"#,
    );
    let warns = repository_warnings(&repo.backend, repo.mover_defaults.as_ref());
    assert_eq!(warns, vec![NFS_FSGROUP_WARNING.to_string()]);
}

#[test]
fn nfs_repo_with_supplemental_groups_does_not_warn() {
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
    volume:
      nfs:
        server: nas.lan
        path: /export/kopia
encryption:
  passwordSecretRef:
    name: creds
moverDefaults:
  podSecurityContext:
    supplementalGroups: [3001]
"#,
    );
    assert!(repository_warnings(&repo.backend, repo.mover_defaults.as_ref()).is_empty());
}

#[test]
fn nfs_repo_with_run_as_user_does_not_warn() {
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
    volume:
      nfs:
        server: nas.lan
        path: /export/kopia
encryption:
  passwordSecretRef:
    name: creds
moverDefaults:
  securityContext:
    runAsUser: 3001
"#,
    );
    assert!(repository_warnings(&repo.backend, repo.mover_defaults.as_ref()).is_empty());
}

#[test]
fn pvc_filesystem_and_object_store_repos_never_warn() {
    // The warning is NFS-specific: a PVC-backed filesystem repo honors fsGroup
    // (block CSI), and object stores have no filesystem permission surface.
    let pvc: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
    volume:
      pvc:
        name: repo-rwx
encryption:
  passwordSecretRef:
    name: creds
"#,
    );
    assert!(repository_warnings(&pvc.backend, pvc.mover_defaults.as_ref()).is_empty());

    let s3: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  s3:
    bucket: b
    endpoint: https://minio
encryption:
  passwordSecretRef:
    name: creds
"#,
    );
    assert!(repository_warnings(&s3.backend, s3.mover_defaults.as_ref()).is_empty());
}

#[test]
fn cluster_nfs_repo_shares_the_same_warning() {
    // ClusterRepository routes through the same helper (backend + moverDefaults).
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
    volume:
      nfs:
        server: nas.lan
        path: /export/kopia
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
"#,
    );
    let warns = repository_warnings(&crepo.backend, crepo.mover_defaults.as_ref());
    assert_eq!(warns, vec![NFS_FSGROUP_WARNING.to_string()]);
}

// --- repository_warnings (s3 caBundleRef + insecureSkipVerify shadowing) ---

#[test]
fn s3_ca_bundle_with_insecure_skip_verify_warns() {
    // insecureSkipVerify maps to kopia's --disable-tls-verification, which wins:
    // the referenced CA bundle is ignored while it is set. Admissible, but the
    // user gets told (through the YAML→JSON path the apiserver uses).
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  s3:
    bucket: b
    endpoint: https://minio.internal
    tls:
      caBundleRef:
        configMapName: internal-ca
      insecureSkipVerify: true
encryption:
  passwordSecretRef:
    name: creds
"#,
    );
    let warns = repository_warnings(&repo.backend, repo.mover_defaults.as_ref());
    assert_eq!(warns, vec![S3_TLS_SKIP_VERIFY_WARNING.to_string()]);
}

#[test]
fn s3_ca_bundle_alone_or_skip_verify_alone_does_not_warn() {
    let bundle_only: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  s3:
    bucket: b
    endpoint: https://minio.internal
    tls:
      caBundleRef:
        configMapName: internal-ca
encryption:
  passwordSecretRef:
    name: creds
"#,
    );
    assert!(
        repository_warnings(&bundle_only.backend, bundle_only.mover_defaults.as_ref()).is_empty()
    );

    let skip_only: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  s3:
    bucket: b
    endpoint: https://minio.internal
    tls:
      insecureSkipVerify: true
encryption:
  passwordSecretRef:
    name: creds
"#,
    );
    assert!(repository_warnings(&skip_only.backend, skip_only.mover_defaults.as_ref()).is_empty());
}

#[test]
fn s3_skip_verify_plus_ca_bundle_stays_admissible_so_persisted_crs_survive_upgrade() {
    // REGRESSION GUARD — severity is deliberate, do not "harden" this to an error.
    // The ClusterRepository (cluster_repository.rs) and RepositoryReplication
    // (repository_replication.rs) reconcilers defensively re-validate the FULL
    // spec on every reconcile and hard-error on failure. caBundleRef +
    // insecureSkipVerify is a combination an existing, working, persisted CR may
    // already carry (skip-verify simply wins at kopia), so promoting it to a hard
    // validation error would brick those CRs on operator upgrade with no
    // admission request in flight for the user to react to. It must stay a
    // warning: full validation passes, the warning surfaces at admission.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  s3:
    bucket: b
    endpoint: https://minio.internal
    tls:
      caBundleRef:
        configMapName: internal-ca
      insecureSkipVerify: true
encryption:
  passwordSecretRef:
    name: creds
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.is_empty(),
        "skip-verify + caBundleRef must keep passing full validation (existing \
         CRs keep reconciling on upgrade), got {errs:?}"
    );
    let warns = repository_warnings(&repo.backend, repo.mover_defaults.as_ref());
    assert_eq!(warns, vec![S3_TLS_SKIP_VERIFY_WARNING.to_string()]);
}
