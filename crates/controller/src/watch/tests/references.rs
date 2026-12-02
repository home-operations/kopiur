use super::*;

#[test]
fn repository_ref_matching_honors_kind_name_and_namespace_default() {
    // Explicit namespace on the ref wins.
    let r = rref(RepositoryKind::Repository, "nas", Some("billing"));
    assert!(ref_targets_repository(&r, Some("other"), "billing", "nas"));
    assert!(!ref_targets_repository(
        &r,
        Some("other"),
        "billing",
        "wrong-name"
    ));
    assert!(!ref_targets_repository(
        &r,
        Some("other"),
        "other-ns",
        "nas"
    ));
    // No explicit namespace → falls back to the consumer's own namespace.
    let r = rref(RepositoryKind::Repository, "nas", None);
    assert!(ref_targets_repository(
        &r,
        Some("billing"),
        "billing",
        "nas"
    ));
    assert!(!ref_targets_repository(
        &r,
        Some("billing"),
        "other-ns",
        "nas"
    ));
    // A ClusterRepository ref never matches a namespaced Repository event.
    let cr = rref(RepositoryKind::ClusterRepository, "nas", None);
    assert!(!ref_targets_repository(
        &cr,
        Some("billing"),
        "billing",
        "nas"
    ));
}

#[test]
fn cluster_repository_ref_matching_ignores_namespace() {
    let cr = rref(RepositoryKind::ClusterRepository, "shared", None);
    assert!(ref_targets_cluster(&cr, "shared"));
    assert!(!ref_targets_cluster(&cr, "other"));
    // A namespaced Repository ref never matches a ClusterRepository event.
    let r = rref(RepositoryKind::Repository, "shared", Some("ns"));
    assert!(!ref_targets_cluster(&r, "shared"));
}

#[test]
fn policy_ref_matching_uses_namespace_default() {
    let p = PolicyRef {
        name: "daily".into(),
        namespace: None,
    };
    assert!(ref_targets_policy(&p, Some("apps"), "apps", "daily"));
    assert!(!ref_targets_policy(&p, Some("apps"), "other", "daily"));
    let p = PolicyRef {
        name: "daily".into(),
        namespace: Some("apps".into()),
    };
    assert!(ref_targets_policy(&p, Some("ignored"), "apps", "daily"));
}

fn enc(name: &str, ns: Option<&str>) -> Encryption {
    Encryption {
        password_secret_ref: SecretKeyRef {
            name: name.into(),
            namespace: ns.map(Into::into),
            key: None,
        },
    }
}

#[test]
fn repo_references_secret_covers_password_and_backend_auth() {
    // Namespaced repo: password Secret defaults to the repo's namespace.
    let fs = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let e = enc("kopia-creds", None);
    assert!(repo_references_secret(
        &fs,
        &e,
        Some("billing"),
        "billing",
        "kopia-creds"
    ));
    // Wrong namespace / wrong name → no match.
    assert!(!repo_references_secret(
        &fs,
        &e,
        Some("billing"),
        "other",
        "kopia-creds"
    ));
    assert!(!repo_references_secret(
        &fs,
        &e,
        Some("billing"),
        "billing",
        "nope"
    ));

    // S3 backend with a separate auth Secret → both the password and the auth
    // Secret are referents.
    let s3 = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: Some(BackendAuth {
            secret_ref: Some(SecretRef {
                name: "s3-creds".into(),
                namespace: None,
            }),
            workload_identity: None,
        }),
        tls: None,
    });
    assert!(repo_references_secret(
        &s3,
        &e,
        Some("billing"),
        "billing",
        "kopia-creds"
    ));
    assert!(repo_references_secret(
        &s3,
        &e,
        Some("billing"),
        "billing",
        "s3-creds"
    ));
    assert!(!repo_references_secret(
        &s3,
        &e,
        Some("billing"),
        "billing",
        "unrelated"
    ));
}

#[test]
fn cluster_repo_references_secret_requires_explicit_namespace() {
    // Cluster-scoped (repo_ns = None): the password ref must pin its own namespace.
    let fs = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let e = enc("kopia-creds", Some("kopia-system"));
    assert!(repo_references_secret(
        &fs,
        &e,
        None,
        "kopia-system",
        "kopia-creds"
    ));
    assert!(!repo_references_secret(
        &fs,
        &e,
        None,
        "elsewhere",
        "kopia-creds"
    ));
    // A ref with no namespace and no repo namespace cannot resolve → never matches.
    let e_no_ns = enc("kopia-creds", None);
    assert!(!repo_references_secret(
        &fs,
        &e_no_ns,
        None,
        "kopia-system",
        "kopia-creds"
    ));
}

/// X-4: the watch adapters are exactly `RepositoryRef::resolves_to` for every
/// (kind × ref-namespace × consumer-namespace × target) combination.
#[test]
fn ref_targets_equal_resolves_to() {
    for kind in [
        RepositoryKind::Repository,
        RepositoryKind::ClusterRepository,
    ] {
        for ref_ns in [None, Some("billing"), Some("other")] {
            let r = rref(kind, "nas", ref_ns);
            for consumer in [None, Some("billing"), Some("apps")] {
                for (tns, tname) in [("billing", "nas"), ("apps", "nas"), ("billing", "x")] {
                    assert_eq!(
                        ref_targets_repository(&r, consumer, tns, tname),
                        r.resolves_to(
                            consumer.unwrap_or_default(),
                            RepositoryKind::Repository,
                            tname,
                            Some(tns)
                        ),
                    );
                }
                for name in ["nas", "x"] {
                    assert_eq!(
                        ref_targets_cluster(&r, name),
                        r.resolves_to(
                            consumer.unwrap_or_default(),
                            RepositoryKind::ClusterRepository,
                            name,
                            None
                        ),
                    );
                }
            }
        }
    }
}
