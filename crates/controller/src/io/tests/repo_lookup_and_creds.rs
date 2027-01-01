use super::*;

// --- repo_lookup: the regression guard for "ClusterRepository references are
// ignored" (controller logged `missing dependency: Repository <ns>/<name>`
// for a `kind: ClusterRepository` config). A ClusterRepository ref MUST map
// to a cluster-scoped lookup, never a namespaced Repository get. ---

#[test]
fn repo_lookup_namespaced_uses_ref_namespace() {
    let r = ref_of(RepositoryKind::Repository, "nas", Some("backups"));
    assert_eq!(
        repo_lookup(&r, "consumer-ns"),
        RepoLookup::Namespaced {
            namespace: "backups".into(),
            name: "nas".into(),
        }
    );
}

#[test]
fn repo_lookup_namespaced_defaults_to_consumer_namespace() {
    let r = ref_of(RepositoryKind::Repository, "nas", None);
    assert_eq!(
        repo_lookup(&r, "consumer-ns"),
        RepoLookup::Namespaced {
            namespace: "consumer-ns".into(),
            name: "nas".into(),
        }
    );
}

#[test]
fn repo_lookup_cluster_is_cluster_scoped_not_namespaced() {
    // This is the bug the user hit: a config referencing
    // `{ kind: ClusterRepository, name: hetzner }` was resolved as a
    // namespaced Repository in the consumer's namespace and never found.
    let r = ref_of(RepositoryKind::ClusterRepository, "hetzner", None);
    assert_eq!(
        repo_lookup(&r, "selfhosted"),
        RepoLookup::Cluster {
            name: "hetzner".into(),
        }
    );
}

#[test]
fn repo_lookup_cluster_ignores_a_stray_namespace() {
    // Even if `namespace` somehow slips through (webhook normally forbids it),
    // a ClusterRepository ref still resolves cluster-scoped — never namespaced.
    let r = ref_of(RepositoryKind::ClusterRepository, "hetzner", Some("oops"));
    assert_eq!(
        repo_lookup(&r, "selfhosted"),
        RepoLookup::Cluster {
            name: "hetzner".into(),
        }
    );
}

#[test]
fn repo_credentials_defaults_password_key() {
    let enc = Encryption {
        password_secret_ref: SecretKeyRef {
            name: "creds".into(),
            namespace: None,
            key: None,
        },
    };
    let c = repo_credentials(&enc);
    assert_eq!(c.secret_name, "creds");
    assert_eq!(c.password_key, "KOPIA_PASSWORD");
}

#[test]
fn repo_credentials_honors_explicit_key_and_namespace() {
    let enc = Encryption {
        password_secret_ref: SecretKeyRef {
            name: "creds".into(),
            namespace: Some("kopia-system".into()),
            key: Some("pw".into()),
        },
    };
    let c = repo_credentials(&enc);
    assert_eq!(c.password_key, "pw");
    assert_eq!(c.namespace.as_deref(), Some("kopia-system"));
}

// The filesystem_repo_path / filesystem_repo_mount_source tests moved with the
// fns to `kopiur_mover::repo_meta`.

#[test]
fn backend_auth_secret_for_s3_and_none_for_filesystem() {
    use kopiur_api::backend::{BackendAuth, S3Backend};
    use kopiur_api::common::SecretRef;
    let s3 = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: Some(BackendAuth {
            secret_ref: Some(SecretRef {
                name: "s3-creds".into(),
                namespace: Some("kopiur-system".into()),
            }),
            workload_identity: None,
        }),
        tls: None,
    });
    assert_eq!(
        backend_auth_secret_ref(&s3).map(|s| s.name.as_str()),
        Some("s3-creds")
    );
    let fs = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    assert!(backend_auth_secret_ref(&fs).is_none());
}

#[test]
fn mover_creds_dedupe_when_password_and_backend_share_a_secret() {
    use kopiur_api::backend::{BackendAuth, S3Backend};
    use kopiur_api::common::{SecretKeyRef, SecretRef};
    let enc = Encryption {
        password_secret_ref: SecretKeyRef {
            name: "kopia-rustfs-creds".into(),
            namespace: Some("kopiur-system".into()),
            key: None,
        },
    };
    let names = |backend: &Backend| -> Vec<String> {
        let refs = mover_creds_secret_refs(backend, &enc, None);
        refs.into_iter().map(|r| r.name).collect()
    };
    // Same secret holds password + AWS keys (the homelab layout) -> one entry.
    let same = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: Some(BackendAuth {
            secret_ref: Some(SecretRef {
                name: "kopia-rustfs-creds".into(),
                namespace: Some("kopiur-system".into()),
            }),
            workload_identity: None,
        }),
        tls: None,
    });
    assert_eq!(names(&same), vec!["kopia-rustfs-creds"]);

    // Separate secrets -> both, password first.
    let split = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: Some(BackendAuth {
            secret_ref: Some(SecretRef {
                name: "s3-creds".into(),
                namespace: Some("kopiur-system".into()),
            }),
            workload_identity: None,
        }),
        tls: None,
    });
    assert_eq!(names(&split), vec!["kopia-rustfs-creds", "s3-creds"]);
}
