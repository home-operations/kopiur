use super::*;
use crate::error::{RepositoryError, ScheduleError};

#[test]
fn replication_auth_same_kind_static_wi_mix_is_rejected() {
    use crate::backend::BackendAuth;
    let static_side = s3_with_auth(Some(BackendAuth {
        secret_ref: Some(secret_ref("creds")),
        workload_identity: None,
    }));
    let wi_side = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("backup-mover")),
    }));
    // Both directions of the same-kind mix leak the static env into the
    // ambient chain and are rejected with the why in the message.
    for (src, dst) in [(&static_side, &wi_side), (&wi_side, &static_side)] {
        let err = validate_replication_auth(src, dst, AuthPairKind::Replication).unwrap_err();
        assert!(
            err.to_string().contains("cannot mix workloadIdentity"),
            "{err}"
        );
    }
    // Same-kind, same auth style on both sides is fine.
    assert!(
        validate_replication_auth(&static_side, &static_side, AuthPairKind::Replication).is_ok()
    );
    assert!(validate_replication_auth(&wi_side, &wi_side, AuthPairKind::Replication).is_ok());
}

#[test]
fn replication_auth_cross_kind_and_gcs_mixes_are_allowed() {
    use crate::backend::{Backend, BackendAuth, GcsBackend};
    let s3_wi = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("backup-mover")),
    }));
    let gcs_static = Backend::Gcs(GcsBackend {
        bucket: "b".into(),
        prefix: None,
        auth: Some(BackendAuth {
            secret_ref: Some(secret_ref("gcs-creds")),
            workload_identity: None,
        }),
    });
    let gcs_wi = Backend::Gcs(GcsBackend {
        bucket: "b".into(),
        prefix: None,
        auth: Some(BackendAuth {
            secret_ref: None,
            workload_identity: Some(wi("backup-mover")),
        }),
    });
    // Cross-kind: the static side's env keys mean nothing to the other cloud.
    assert!(validate_replication_auth(&s3_wi, &gcs_static, AuthPairKind::Replication).is_ok());
    // GCS static creds travel as a --credentials-file path, never ambient env,
    // so even a same-kind GCS mix is safe.
    assert!(validate_replication_auth(&gcs_wi, &gcs_static, AuthPairKind::Replication).is_ok());
    assert!(validate_replication_auth(&gcs_static, &gcs_wi, AuthPairKind::Replication).is_ok());
}

#[test]
fn replication_auth_both_wi_must_share_the_service_account() {
    use crate::backend::BackendAuth;
    let wi_a = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("sa-a")),
    }));
    let wi_b = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("sa-b")),
    }));
    let err = validate_replication_auth(&wi_a, &wi_b, AuthPairKind::Replication).unwrap_err();
    let msg = err.to_string();
    // The message names both SAs and says the fix (one SA, both stores).
    assert!(msg.contains("sa-a") && msg.contains("sa-b"), "{msg}");
    assert!(msg.contains("same"), "{msg}");
}

#[test]
fn replication_destination_secret_in_another_namespace_is_rejected() {
    use crate::backend::BackendAuth;
    use crate::validate::backend::validate_replication_destination_secret_namespace;
    let dest = s3_with_auth(Some(BackendAuth {
        secret_ref: Some(crate::common::SecretRef {
            name: "r2-creds".into(),
            namespace: Some("other-ns".into()),
        }),
        workload_identity: None,
    }));
    let err =
        validate_replication_destination_secret_namespace(&direct(&dest), "team-a").unwrap_err();
    let msg = err.to_string();
    // What/why/fix: names the Secret, both namespaces, and why envFrom can't reach it.
    assert!(msg.contains("r2-creds"), "{msg}");
    assert!(msg.contains("other-ns") && msg.contains("team-a"), "{msg}");
    assert!(msg.contains("can only read Secrets there"), "{msg}");
}

#[test]
fn replication_destination_secret_same_or_absent_namespace_is_allowed() {
    use crate::backend::{Backend, BackendAuth, FilesystemBackend};
    use crate::validate::backend::validate_replication_destination_secret_namespace;
    // Absent namespace = same namespace as the CR.
    let absent = s3_with_auth(Some(BackendAuth {
        secret_ref: Some(secret_ref("r2-creds")),
        workload_identity: None,
    }));
    assert!(validate_replication_destination_secret_namespace(&direct(&absent), "team-a").is_ok());
    // Explicit same namespace.
    let same = s3_with_auth(Some(BackendAuth {
        secret_ref: Some(crate::common::SecretRef {
            name: "r2-creds".into(),
            namespace: Some("team-a".into()),
        }),
        workload_identity: None,
    }));
    assert!(validate_replication_destination_secret_namespace(&direct(&same), "team-a").is_ok());
    // Workload identity — no auth Secret at all.
    let wi_dest = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("backup-mover")),
    }));
    assert!(validate_replication_destination_secret_namespace(&direct(&wi_dest), "team-a").is_ok());
    // Filesystem — no credentials.
    let fs = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    assert!(validate_replication_destination_secret_namespace(&direct(&fs), "team-a").is_ok());
}

#[test]
fn replication_valid_spec_has_no_errors() {
    use crate::backend::{Backend, S3Backend};
    let spec = replication_spec(
        repo_ref(RepositoryKind::Repository, None),
        Backend::S3(S3Backend {
            bucket: "mirror".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        "0 5 * * *",
    );
    assert!(validate_repository_replication(&spec).is_empty());
}

#[test]
fn replication_rejects_bad_cron_and_bad_clusterrepo_ref() {
    use crate::backend::{Backend, S3Backend};
    // A ClusterRepository sourceRef with a namespace + a bad cron → two errors.
    let spec = replication_spec(
        repo_ref(RepositoryKind::ClusterRepository, Some("oops")),
        Backend::S3(S3Backend {
            bucket: "mirror".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        "not a cron",
    );
    let errs = validate_repository_replication(&spec);
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::Repository(RepositoryError::ClusterRepoNamespaceForbidden { .. })
    )));
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::Schedule(ScheduleError::InvalidCron { .. })
    )));
}

#[test]
fn replication_rejects_invalid_destination_backend_content() {
    use crate::backend::{Backend, FilesystemBackend, NfsVolume, RepoVolume};
    // A filesystem destination with a relative NFS repo path is invalid content.
    let spec = replication_spec(
        repo_ref(RepositoryKind::Repository, None),
        Backend::Filesystem(FilesystemBackend {
            path: "/mirror".into(),
            volume: Some(RepoVolume::Nfs(NfsVolume {
                server: "nas".into(),
                path: "relative/path".into(),
            })),
        }),
        "0 5 * * *",
    );
    let errs = validate_repository_replication(&spec);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidFieldValue { .. }))
    );
}

#[test]
fn replication_destination_inherits_s3_tls_rules() {
    use crate::common::TlsConfig;
    // The destination backend routes through the same validate_backend as
    // Repository/ClusterRepository, so the caBundleRef + disableTls
    // contradiction is rejected here too — the rules cannot fork per kind.
    let spec = replication_spec(
        repo_ref(RepositoryKind::Repository, None),
        s3_with_tls(TlsConfig {
            ca_bundle_ref: Some(ca_ref(Some("internal-ca"), None)),
            disable_tls: true,
            ..Default::default()
        }),
        "0 5 * * *",
    );
    let errs = validate_repository_replication(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::MutuallyExclusive { a, b, .. }
                if a == "tls.caBundleRef" && b == "tls.disableTls"
        )),
        "destination must inherit the S3 tls rules, got {errs:?}"
    );
}

#[test]
fn replication_sync_all_zero_is_valid() {
    // #216: a `sync` block is optional and every field individually optional;
    // a fully-populated but in-range block must not error.
    use crate::backend::{Backend, S3Backend};
    use crate::repository_replication::SyncOptions;
    let mut spec = replication_spec(
        repo_ref(RepositoryKind::Repository, None),
        Backend::S3(S3Backend {
            bucket: "mirror".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        "0 5 * * *",
    );
    spec.sync = Some(SyncOptions {
        parallel: Some(4),
        delete_extra: true,
        must_exist: Some(false),
        times: Some(true),
        update: Some(false),
        max_download_speed_bytes_per_second: Some(1_000_000),
        max_upload_speed_bytes_per_second: Some(500_000),
    });
    assert!(validate_repository_replication(&spec).is_empty());
}

#[test]
fn replication_sync_rejects_zero_parallel_and_zero_speeds() {
    // #216: `parallel`/the speed caps must be >= 1 — 0 is meaningless for a copy
    // parallelism or a throughput cap, and would otherwise silently reach kopia's
    // argv as `--parallel 0` etc.
    use crate::backend::{Backend, S3Backend};
    use crate::repository_replication::SyncOptions;
    let mut spec = replication_spec(
        repo_ref(RepositoryKind::Repository, None),
        Backend::S3(S3Backend {
            bucket: "mirror".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        "0 5 * * *",
    );
    spec.sync = Some(SyncOptions {
        parallel: Some(0),
        max_download_speed_bytes_per_second: Some(0),
        max_upload_speed_bytes_per_second: Some(0),
        ..Default::default()
    });
    let errs = validate_repository_replication(&spec);
    let invalid_count = errs
        .iter()
        .filter(|e| matches!(e, ValidationError::InvalidFieldValue { .. }))
        .count();
    assert_eq!(
        invalid_count, 3,
        "parallel + both speed caps must each be rejected independently, got {errs:?}"
    );
}

#[test]
fn replication_destination_differs_decision() {
    use crate::backend::{Backend, FilesystemBackend, S3Backend};
    let fs_a = Backend::Filesystem(FilesystemBackend {
        path: "/a".into(),
        volume: None,
    });
    let fs_a2 = Backend::Filesystem(FilesystemBackend {
        path: "/a".into(),
        volume: None,
    });
    let fs_b = Backend::Filesystem(FilesystemBackend {
        path: "/b".into(),
        volume: None,
    });
    // Same path → same target (self-replication).
    assert!(!replication_destination_differs(&fs_a, &fs_a2));
    // Different path → differ.
    assert!(replication_destination_differs(&fs_a, &fs_b));
    // S3 differs from filesystem.
    let s3 = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: None,
        tls: None,
    });
    assert!(replication_destination_differs(&fs_a, &s3));
    // Same S3 bucket+prefix (and same endpoint/region) → same target.
    let s3b = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: None,
        tls: None,
    });
    assert!(!replication_destination_differs(&s3, &s3b));
}

#[test]
fn replication_destination_differs_by_s3_endpoint_and_region() {
    // Issue #248: two DISTINCT S3 providers that happen to share a bucket name
    // (`kopiur`, no prefix) must be treated as different targets — keying on
    // bucket+prefix alone wrongly collapsed them to one and rejected the
    // replication as a self-replication.
    use crate::backend::{Backend, S3Backend};
    let s3 = |endpoint: Option<&str>, region: Option<&str>| {
        Backend::S3(S3Backend {
            bucket: "kopiur".into(),
            prefix: None,
            endpoint: endpoint.map(Into::into),
            region: region.map(Into::into),
            auth: None,
            tls: None,
        })
    };
    let nas = s3(Some("nas.example:3000"), None);
    let e2 = s3(Some("t3u7.fra3.idrivee2-58.com"), Some("eu-central-2"));
    // Different endpoints → distinct targets (the exact reported case).
    assert!(replication_destination_differs(&nas, &e2));
    // Same bucket, differ only by region → still distinct targets.
    let aws_us = s3(None, Some("us-east-1"));
    let aws_eu = s3(None, Some("eu-west-1"));
    assert!(replication_destination_differs(&aws_us, &aws_eu));
    // Fully identical endpoint+region+bucket+prefix → same target (a real
    // self-replication is still correctly rejected).
    assert!(!replication_destination_differs(
        &nas,
        &s3(Some("nas.example:3000"), None)
    ));
}

#[test]
fn replication_destination_differs_by_azure_account_and_fs_volume() {
    // Same class of bug as #248 on the other backends that carry an
    // above-the-container/path discriminator.
    use crate::backend::{
        AzureBackend, Backend, FilesystemBackend, NfsVolume, PvcVolume, RepoVolume,
    };
    let azure = |account: Option<&str>| {
        Backend::Azure(AzureBackend {
            container: "kopiur".into(),
            prefix: None,
            storage_account: account.map(Into::into),
            auth: None,
        })
    };
    // Same container name under two different storage accounts → distinct.
    assert!(replication_destination_differs(
        &azure(Some("acctprod")),
        &azure(Some("acctdr")),
    ));

    // Filesystem: the same in-pod mount path (`/repo`, the common default)
    // backed by two different volumes → distinct targets.
    let fs = |vol: Option<RepoVolume>| {
        Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: vol,
        })
    };
    let pvc_a = fs(Some(RepoVolume::Pvc(PvcVolume {
        name: "repo-a".into(),
    })));
    let pvc_b = fs(Some(RepoVolume::Pvc(PvcVolume {
        name: "repo-b".into(),
    })));
    assert!(replication_destination_differs(&pvc_a, &pvc_b));
    let nfs = fs(Some(RepoVolume::Nfs(NfsVolume {
        server: "nas.lan".into(),
        path: "/export/kopia".into(),
    })));
    assert!(replication_destination_differs(&pvc_a, &nfs));
    // Same path + same PVC → same target.
    assert!(!replication_destination_differs(
        &pvc_a,
        &fs(Some(RepoVolume::Pvc(PvcVolume {
            name: "repo-a".into()
        }))),
    ));
}
