use super::*;
use crate::error::{ReplicationError, SeedError};

// --- validate_backend (filesystem inline-NFS repo content) ---

#[test]
fn filesystem_nfs_repo_volume_valid_passes() {
    use crate::backend::{Backend, FilesystemBackend, NfsVolume, RepoVolume};
    let b = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: Some(RepoVolume::Nfs(NfsVolume {
            server: "nas.lan".into(),
            path: "/export/kopia".into(),
        })),
    });
    assert!(validate_backend(&b).is_ok());
}

#[test]
fn filesystem_nfs_repo_volume_relative_path_is_rejected() {
    use crate::backend::{Backend, FilesystemBackend, NfsVolume, RepoVolume};
    let b = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: Some(RepoVolume::Nfs(NfsVolume {
            server: "nas.lan".into(),
            path: "export/kopia".into(), // not absolute
        })),
    });
    assert!(matches!(
        validate_backend(&b),
        Err(ValidationError::InvalidFieldValue { .. })
    ));
}

#[test]
fn filesystem_pvc_and_object_backends_need_no_content_check() {
    use crate::backend::{Backend, FilesystemBackend, PvcVolume, RepoVolume, S3Backend};
    let pvc = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: Some(RepoVolume::Pvc(PvcVolume {
            name: "repo-pvc".into(),
        })),
    });
    let bare = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let s3 = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: None,
        tls: None,
    });
    assert!(validate_backend(&pvc).is_ok());
    assert!(validate_backend(&bare).is_ok());
    assert!(validate_backend(&s3).is_ok());
}

#[test]
fn gdrive_requires_a_folder_id() {
    use crate::backend::{Backend, GdriveBackend};
    let ok = Backend::Gdrive(GdriveBackend {
        folder_id: "0ABC".into(),
        credentials_secret_ref: None,
    });
    assert!(validate_backend(&ok).is_ok());
    let empty = Backend::Gdrive(GdriveBackend {
        folder_id: "  ".into(),
        credentials_secret_ref: None,
    });
    assert!(validate_backend(&empty).is_err());
}

#[test]
fn rclone_startup_timeout_must_be_a_go_duration() {
    use crate::backend::{Backend, RcloneBackend};
    let mk = |t: Option<&str>| {
        Backend::Rclone(RcloneBackend {
            remote_path: "r:bucket".into(),
            config_secret_ref: None,
            startup_timeout: t.map(str::to_string),
        })
    };
    assert!(validate_backend(&mk(Some("2m"))).is_ok());
    assert!(validate_backend(&mk(None)).is_ok());
    assert!(validate_backend(&mk(Some("soon"))).is_err());
}

#[test]
fn s3_tls_ca_bundle_with_configmap_name_passes() {
    use crate::common::TlsConfig;
    // With and without an explicit key (absent key = the `ca.crt` default).
    for key in [None, Some("bundle.pem")] {
        let b = s3_with_tls(TlsConfig {
            ca_bundle_ref: Some(ca_ref(Some("internal-ca"), key)),
            ..Default::default()
        });
        assert!(validate_backend(&b).is_ok(), "key {key:?} must pass");
    }
    // A bare tls block (no caBundleRef) stays valid too.
    assert!(validate_backend(&s3_with_tls(TlsConfig::default())).is_ok());
}

#[test]
fn s3_tls_ca_bundle_without_configmap_name_is_rejected() {
    use crate::common::TlsConfig;
    // `configMapName` is Option for API growth, so `caBundleRef: {}` (or an empty
    // name) parses — but it is a dead reference that could never resolve. Reject
    // it at admission instead of silently dropping it (same posture as the
    // replication `inherit` rejection in validate_repository_replication).
    for name in [None, Some("")] {
        let b = s3_with_tls(TlsConfig {
            ca_bundle_ref: Some(ca_ref(name, None)),
            ..Default::default()
        });
        match validate_backend(&b) {
            Err(ValidationError::InvalidFieldValue { field, reason }) => {
                assert!(field.contains("tls.caBundleRef.configMapName"), "{field}");
                assert!(reason.contains("set configMapName"), "{reason}");
            }
            other => panic!("configMapName {name:?} must be rejected, got {other:?}"),
        }
    }
}

#[test]
fn s3_tls_ca_bundle_configmap_name_must_be_dns1123() {
    use crate::common::TlsConfig;
    let b = s3_with_tls(TlsConfig {
        ca_bundle_ref: Some(ca_ref(Some("Not_A_Valid_Name!"), None)),
        ..Default::default()
    });
    assert!(matches!(
        validate_backend(&b),
        Err(ValidationError::InvalidFieldValue { .. })
    ));
}

#[test]
fn s3_tls_ca_bundle_plus_disable_tls_is_rejected() {
    use crate::common::TlsConfig;
    // Contradiction: --disable-tls means no TLS handshake at all, so the CA
    // bundle can never be consulted.
    let b = s3_with_tls(TlsConfig {
        ca_bundle_ref: Some(ca_ref(Some("internal-ca"), None)),
        disable_tls: true,
        ..Default::default()
    });
    match validate_backend(&b) {
        Err(ValidationError::MutuallyExclusive { a, b, context }) => {
            assert_eq!(a, "tls.caBundleRef");
            assert_eq!(b, "tls.disableTls");
            assert!(context.contains("CA bundle is never used"), "{context}");
        }
        other => panic!("caBundleRef + disableTls must be rejected, got {other:?}"),
    }
}

#[test]
fn s3_tls_ca_bundle_blank_key_is_rejected() {
    use crate::common::TlsConfig;
    // An explicitly blank key would shadow the `ca.crt` default and never match
    // a real ConfigMap key.
    for key in ["", "   "] {
        let b = s3_with_tls(TlsConfig {
            ca_bundle_ref: Some(ca_ref(Some("internal-ca"), Some(key))),
            ..Default::default()
        });
        match validate_backend(&b) {
            Err(ValidationError::InvalidFieldValue { field, reason }) => {
                assert!(field.contains("tls.caBundleRef.key"), "{field}");
                assert!(reason.contains("ca.crt"), "{reason}");
            }
            other => panic!("blank key {key:?} must be rejected, got {other:?}"),
        }
    }
}

#[test]
fn s3_tls_ca_bundle_plus_insecure_skip_verify_passes_validation() {
    use crate::common::TlsConfig;
    // Shadowed-but-working: kopia's --disable-tls-verification wins and ignores
    // the bundle. This is an admission WARNING (see the repository_warnings
    // tests), deliberately not an error.
    let b = s3_with_tls(TlsConfig {
        ca_bundle_ref: Some(ca_ref(Some("internal-ca"), None)),
        insecure_skip_verify: true,
        ..Default::default()
    });
    assert!(validate_backend(&b).is_ok());
}

#[test]
fn backend_auth_secret_ref_xor_workload_identity() {
    use crate::backend::BackendAuth;
    // Either alone is fine; an empty block is fine (keys may ride the
    // password Secret); both together are ambiguous and rejected.
    let secret_only = s3_with_auth(Some(BackendAuth {
        secret_ref: Some(secret_ref("creds")),
        workload_identity: None,
    }));
    let wi_only = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("backup-mover")),
    }));
    let empty = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: None,
    }));
    assert!(validate_backend(&secret_only).is_ok());
    assert!(validate_backend(&wi_only).is_ok());
    assert!(validate_backend(&empty).is_ok());

    let both = s3_with_auth(Some(BackendAuth {
        secret_ref: Some(secret_ref("creds")),
        workload_identity: Some(wi("backup-mover")),
    }));
    let err = validate_backend(&both).unwrap_err();
    assert!(matches!(err, ValidationError::MutuallyExclusive { .. }));
    let msg = err.to_string();
    assert!(msg.contains("auth.secretRef"), "{msg}");
    assert!(msg.contains("auth.workloadIdentity"), "{msg}");
}

#[test]
fn workload_identity_service_account_name_must_be_dns1123() {
    use crate::backend::BackendAuth;
    for bad in ["", "Has-Caps", "trailing-", "-leading", "under_score"] {
        let b = s3_with_auth(Some(BackendAuth {
            secret_ref: None,
            workload_identity: Some(wi(bad)),
        }));
        let err = validate_backend(&b).expect_err(&format!("SA name {bad:?} must be rejected"));
        // The message names the full field path so the user knows where to look.
        assert!(
            err.to_string()
                .contains("auth.workloadIdentity.serviceAccountName"),
            "{err}"
        );
    }
    let ok = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("backup-mover.v2")),
    }));
    assert!(validate_backend(&ok).is_ok());
}

#[test]
fn azure_workload_identity_requires_storage_account() {
    use crate::backend::{AzureBackend, Backend, BackendAuth};
    let azure = |storage_account: Option<&str>| {
        Backend::Azure(AzureBackend {
            container: "c".into(),
            prefix: None,
            storage_account: storage_account.map(str::to_string),
            auth: Some(BackendAuth {
                secret_ref: None,
                workload_identity: Some(wi("backup-mover")),
            }),
        })
    };
    let err = validate_backend(&azure(None)).unwrap_err();
    let msg = err.to_string();
    // What/why/fix: the webhook injects tenant/client/token, not the account.
    assert!(msg.contains("storageAccount"), "{msg}");
    assert!(msg.contains("workloadIdentity"), "{msg}");
    assert!(validate_backend(&azure(Some("acct"))).is_ok());
}

// --- backend_pair (API-3): one home for the source/destination pair rules ---

fn pair_backend(v: serde_json::Value) -> crate::backend::Backend {
    serde_json::from_value(v).expect("backend decodes")
}

/// Every `PairKind` reports its OWN same-storage, mount-collision and auth
/// wording, and every failing rule accumulates (in check order).
#[test]
fn backend_pair_reports_variant_per_kind() {
    let fs = || {
        pair_backend(serde_json::json!({
            "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "same" } } }
        }))
    };
    let s3 = |endpoint: &str, auth: serde_json::Value| {
        pair_backend(serde_json::json!({
            "s3": { "bucket": "b", "endpoint": endpoint, "auth": auth }
        }))
    };
    let wi = serde_json::json!({ "workloadIdentity": { "serviceAccountName": "wi-sa" } });
    let stat = serde_json::json!({ "secretRef": { "name": "s3-creds" } });
    let sr = || PairKind::SnapshotReplication {
        source_ref: "Repository src".into(),
        destination_ref: "Repository dst".into(),
    };

    // Same fs storage AND one in-pod mount path: two errors, per-kind variants.
    let fs_backend = fs().kind_str().to_string();
    assert_eq!(
        backend_pair(&fs(), &fs(), PairKind::RepositoryReplication),
        vec![
            ReplicationError::ReplicationDestinationSameAsSource {
                backend: fs_backend.clone()
            }
            .into(),
            ValidationError::Replication(ReplicationError::ReplicationMountPathCollision {
                path: "/repo".into()
            }),
        ]
    );
    assert_eq!(
        backend_pair(&fs(), &fs(), sr()),
        vec![
            ReplicationError::SnapshotReplicationSameStorage {
                source_ref: "Repository src".into(),
                destination_ref: "Repository dst".into(),
                backend: fs_backend.clone(),
            }
            .into(),
            ValidationError::Replication(ReplicationError::ReplicationMountPathCollision {
                path: "/repo".into()
            }),
        ]
    );
    assert_eq!(
        backend_pair(&fs(), &fs(), PairKind::Seed),
        vec![
            SeedError::SeedSourceSameAsRepository {
                backend: fs_backend
            }
            .into(),
            ValidationError::Seed(SeedError::SeedMountPathCollision {
                path: "/repo".into()
            }),
        ]
    );

    // Distinct storage, same-kind static/workload-identity mix: the auth
    // rejection names each kind's own field.
    let a = s3("https://minio-a", wi.clone());
    let b = s3("https://minio-b", stat.clone());
    for (kind, field) in [
        (PairKind::RepositoryReplication, "destination backend auth"),
        (sr(), "destination backend auth"),
        (PairKind::Seed, "seed.from.backend auth"),
    ] {
        let errs = backend_pair(&a, &b, kind.clone());
        assert_eq!(errs.len(), 1, "{kind:?}: {errs:?}");
        match &errs[0] {
            ValidationError::InvalidFieldValue { field: f, .. } => {
                assert_eq!(f, field, "{kind:?}")
            }
            other => panic!("{kind:?}: expected the auth rejection, got {other:?}"),
        }
    }

    // Same storage AND an auth mix: both reported, same-storage first.
    let errs = backend_pair(
        &s3("https://minio-a", wi),
        &s3("https://minio-a", stat),
        PairKind::RepositoryReplication,
    );
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(matches!(
        errs[0],
        ValidationError::Replication(ReplicationError::ReplicationDestinationSameAsSource { .. })
    ));
    assert!(matches!(errs[1], ValidationError::InvalidFieldValue { .. }));

    // A clean pair: nothing.
    let clean = |path: &str, pvc: &str| {
        pair_backend(serde_json::json!({
            "filesystem": { "path": path, "volume": { "pvc": { "name": pvc } } }
        }))
    };
    assert!(backend_pair(&clean("/repo", "a"), &clean("/repo-dst", "b"), sr()).is_empty());
}
