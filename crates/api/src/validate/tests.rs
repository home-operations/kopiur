use super::*;
use crate::cluster_repository::{AllowedNamespaces, ClusterRepositorySpec};
use crate::common::{
    DeletionPolicy, FailurePolicy, Identity, RepositoryKind, RepositoryMode, RepositoryRef,
    Retention, ScheduleDeletePolicy,
};
use crate::maintenance::RepositoryMaintenanceSpec;
use crate::repository::{RepositoryHealthSpec, RepositorySpec};
use crate::repository_replication::RepositoryReplicationSpec;
use crate::restore::{RestoreSource, RestoreSpec, RestoreTarget};
use crate::snapshot::{Origin, SnapshotSpec};
use crate::snapshot_policy::{Hook, HttpHeader, SnapshotPolicySpec, Source};
use crate::snapshot_replication::SnapshotReplicationSpec;
use crate::snapshot_schedule::SnapshotScheduleSpec;
use k8s_openapi::api::core::v1::ResourceRequirements;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use std::collections::BTreeMap;

fn repo_ref(kind: RepositoryKind, ns: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: "r".to_string(),
        namespace: ns.map(String::from),
    }
}

// --- validate_repository_ref ---

#[test]
fn cluster_repo_ref_forbids_namespace() {
    let err = validate_repository_ref(&repo_ref(RepositoryKind::ClusterRepository, Some("x")))
        .unwrap_err();
    assert_eq!(
        err,
        ValidationError::ClusterRepoNamespaceForbidden {
            namespace: "x".to_string()
        }
    );
}

#[test]
fn cluster_repo_ref_without_namespace_ok() {
    assert!(validate_repository_ref(&repo_ref(RepositoryKind::ClusterRepository, None)).is_ok());
}

#[test]
fn namespaced_repo_ref_allows_namespace() {
    assert!(validate_repository_ref(&repo_ref(RepositoryKind::Repository, Some("other"))).is_ok());
    assert!(validate_repository_ref(&repo_ref(RepositoryKind::Repository, None)).is_ok());
}

// --- validate_consumer_against_cluster_repo ---

#[test]
fn consumer_allowed_via_list() {
    let allowed = AllowedNamespaces::List(vec!["billing".into(), "staging".into()]);
    assert!(validate_consumer_against_cluster_repo("billing", "repo", &allowed, None).is_ok());
}

#[test]
fn consumer_denied_via_list() {
    let allowed = AllowedNamespaces::List(vec!["billing".into()]);
    let err = validate_consumer_against_cluster_repo("evil", "repo", &allowed, None).unwrap_err();
    assert_eq!(
        err,
        ValidationError::ConsumerNamespaceNotAllowed {
            namespace: "evil".to_string(),
            repo: "repo".to_string()
        }
    );
}

#[test]
fn consumer_allowed_via_all_true_denied_via_all_false() {
    assert!(
        validate_consumer_against_cluster_repo("any", "repo", &AllowedNamespaces::All(true), None)
            .is_ok()
    );
    assert!(
        validate_consumer_against_cluster_repo("any", "repo", &AllowedNamespaces::All(false), None)
            .is_err()
    );
}

#[test]
fn consumer_allowed_via_selector_match() {
    let sel = LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "kopiur.home-operations.com/tier".to_string(),
            "enterprise".to_string(),
        )])),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    let labels = BTreeMap::from([(
        "kopiur.home-operations.com/tier".to_string(),
        "enterprise".to_string(),
    )]);
    assert!(validate_consumer_against_cluster_repo("ns", "repo", &allowed, Some(&labels)).is_ok());
}

#[test]
fn consumer_denied_via_selector_mismatch() {
    let sel = LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "kopiur.home-operations.com/tier".to_string(),
            "enterprise".to_string(),
        )])),
        ..Default::default()
    };
    let allowed = AllowedNamespaces::Selector(sel);
    let labels = BTreeMap::from([(
        "kopiur.home-operations.com/tier".to_string(),
        "free".to_string(),
    )]);
    assert!(validate_consumer_against_cluster_repo("ns", "repo", &allowed, Some(&labels)).is_err());
}

#[test]
fn selector_without_labels_fails_closed() {
    let allowed = AllowedNamespaces::Selector(LabelSelector::default());
    let err = validate_consumer_against_cluster_repo("ns", "repo", &allowed, None).unwrap_err();
    assert_eq!(
        err,
        ValidationError::SelectorLabelsUnavailable {
            namespace: "ns".to_string(),
            repo: "repo".to_string()
        }
    );
}

/// The tenancy gate is now evaluated by the CONTROLLER too (issue #677: a
/// consumer admitted while its ClusterRepository did not exist yet), so the
/// shared validator must fail CLOSED on `matchExpressions` — the old
/// "treated as no constraint" posture would let any namespace through a
/// `matchExpressions`-only gate once admission is out of the picture.
#[test]
fn selector_match_expressions_are_evaluated_fail_closed() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement;
    let req = |operator: &str, values: Option<Vec<&str>>| LabelSelectorRequirement {
        key: "tier".into(),
        operator: operator.into(),
        values: values.map(|v| v.into_iter().map(String::from).collect()),
    };
    let gate = |r: LabelSelectorRequirement| {
        AllowedNamespaces::Selector(LabelSelector {
            match_expressions: Some(vec![r]),
            ..Default::default()
        })
    };
    let gold = BTreeMap::from([("tier".to_string(), "gold".to_string())]);
    let none = BTreeMap::new();
    let check = |allowed: &AllowedNamespaces, labels: &BTreeMap<String, String>| {
        validate_consumer_against_cluster_repo("ns", "repo", allowed, Some(labels)).is_ok()
    };
    assert!(check(&gate(req("In", Some(vec!["gold"]))), &gold));
    assert!(!check(&gate(req("In", Some(vec!["silver"]))), &gold));
    assert!(!check(&gate(req("In", Some(vec!["gold"]))), &none));
    assert!(check(&gate(req("NotIn", Some(vec!["silver"]))), &gold));
    assert!(!check(&gate(req("NotIn", Some(vec!["gold"]))), &gold));
    assert!(check(&gate(req("Exists", None)), &gold));
    assert!(!check(&gate(req("Exists", None)), &none));
    assert!(check(&gate(req("DoesNotExist", None)), &none));
    assert!(!check(&gate(req("DoesNotExist", None)), &gold));
    // An operator this build does not know is a DENY on a security gate.
    assert!(!check(&gate(req("Bogus", None)), &gold));
}

// --- validate_backup_deletion_policy ---

#[test]
fn discovered_accepts_none_and_retain() {
    assert!(validate_backup_deletion_policy(Origin::Discovered, None).is_ok());
    assert!(
        validate_backup_deletion_policy(Origin::Discovered, Some(DeletionPolicy::Retain)).is_ok()
    );
}

#[test]
fn discovered_rejects_delete_and_orphan() {
    assert_eq!(
        validate_backup_deletion_policy(Origin::Discovered, Some(DeletionPolicy::Delete))
            .unwrap_err(),
        ValidationError::DiscoveredMustRetain {
            got: "Delete".to_string()
        }
    );
    assert!(matches!(
        validate_backup_deletion_policy(Origin::Discovered, Some(DeletionPolicy::Orphan)),
        Err(ValidationError::DiscoveredMustRetain { .. })
    ));
}

#[test]
fn produced_origins_accept_any_policy() {
    for o in [Origin::Scheduled, Origin::Manual] {
        for p in [
            None,
            Some(DeletionPolicy::Delete),
            Some(DeletionPolicy::Retain),
            Some(DeletionPolicy::Orphan),
        ] {
            assert!(validate_backup_deletion_policy(o, p).is_ok());
        }
    }
}

#[test]
fn adopted_and_replicated_accept_any_policy() {
    // Unlike `discovered`, an adopted row was deliberately re-attached to a
    // SnapshotPolicy so it is managed like a produced backup — any deletionPolicy
    // (including None/Delete/Orphan) is legal. A replicated copy CR is likewise
    // operator-managed (its replication run minted BOTH the dest manifest and
    // the CR), so any policy is legal there too.
    for o in [Origin::Adopted, Origin::Replicated] {
        for p in [
            None,
            Some(DeletionPolicy::Delete),
            Some(DeletionPolicy::Retain),
            Some(DeletionPolicy::Orphan),
        ] {
            assert!(validate_backup_deletion_policy(o, p).is_ok(), "{o:?}");
        }
    }
}

// --- validate_source ---

#[test]
fn source_with_both_pvc_and_selector_is_rejected() {
    use crate::snapshot_policy::{PvcSelector, PvcSource};
    let src = Source {
        pvc: Some(PvcSource { name: "p".into() }),
        pvc_selector: Some(PvcSelector {
            namespace_selector: None,
            label_selector: None,
        }),
        nfs: None,
        source_path_override: None,
        source_path_strategy: None,
        ..Default::default()
    };
    assert!(matches!(
        validate_source(&src),
        Err(ValidationError::MutuallyExclusive { .. })
    ));
}

#[test]
fn source_with_neither_is_rejected() {
    let src = Source {
        pvc: None,
        pvc_selector: None,
        nfs: None,
        source_path_override: None,
        source_path_strategy: None,
        ..Default::default()
    };
    assert!(matches!(
        validate_source(&src),
        Err(ValidationError::MissingRequiredField { .. })
    ));
}

#[test]
fn nfs_source_alone_is_accepted() {
    let src = Source {
        pvc: None,
        pvc_selector: None,
        nfs: Some(NfsVolume {
            server: "nas.lan".into(),
            path: "/export/media".into(),
        }),
        source_path_override: None,
        source_path_strategy: None,
        ..Default::default()
    };
    assert!(validate_source(&src).is_ok());
}

#[test]
fn nfs_source_with_pvc_is_mutually_exclusive() {
    use crate::snapshot_policy::PvcSource;
    let src = Source {
        pvc: Some(PvcSource { name: "p".into() }),
        pvc_selector: None,
        nfs: Some(NfsVolume {
            server: "nas.lan".into(),
            path: "/export/media".into(),
        }),
        source_path_override: None,
        source_path_strategy: None,
        ..Default::default()
    };
    assert!(matches!(
        validate_source(&src),
        Err(ValidationError::MutuallyExclusive { .. })
    ));
}

#[test]
fn nfs_source_with_relative_path_is_rejected() {
    let src = Source {
        pvc: None,
        pvc_selector: None,
        nfs: Some(NfsVolume {
            server: "nas.lan".into(),
            path: "export/media".into(),
        }),
        source_path_override: None,
        source_path_strategy: None,
        ..Default::default()
    };
    assert!(matches!(
        validate_source(&src),
        Err(ValidationError::InvalidFieldValue { .. })
    ));
}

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

// --- validate_backend_tls (s3 tls.caBundleRef consistency) ---

fn s3_with_tls(tls: crate::common::TlsConfig) -> crate::backend::Backend {
    use crate::backend::{Backend, S3Backend};
    Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: Some("https://minio.internal".into()),
        region: None,
        auth: None,
        tls: Some(tls),
    })
}

fn ca_ref(name: Option<&str>, key: Option<&str>) -> crate::common::ConfigMapKeyRef {
    crate::common::ConfigMapKeyRef {
        config_map_name: name.map(str::to_string),
        key: key.map(str::to_string),
    }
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

// --- validate_backend_auth / workload identity ---

fn s3_with_auth(auth: Option<crate::backend::BackendAuth>) -> crate::backend::Backend {
    use crate::backend::{Backend, S3Backend};
    Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth,
        tls: None,
    })
}

fn wi(sa: &str) -> crate::backend::WorkloadIdentity {
    crate::backend::WorkloadIdentity {
        service_account_name: sa.into(),
    }
}

fn secret_ref(name: &str) -> crate::common::SecretRef {
    crate::common::SecretRef {
        name: name.into(),
        namespace: None,
    }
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
    let err = validate_replication_destination_secret_namespace(&dest, "team-a").unwrap_err();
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
    assert!(validate_replication_destination_secret_namespace(&absent, "team-a").is_ok());
    // Explicit same namespace.
    let same = s3_with_auth(Some(BackendAuth {
        secret_ref: Some(crate::common::SecretRef {
            name: "r2-creds".into(),
            namespace: Some("team-a".into()),
        }),
        workload_identity: None,
    }));
    assert!(validate_replication_destination_secret_namespace(&same, "team-a").is_ok());
    // Workload identity — no auth Secret at all.
    let wi_dest = s3_with_auth(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(wi("backup-mover")),
    }));
    assert!(validate_replication_destination_secret_namespace(&wi_dest, "team-a").is_ok());
    // Filesystem — no credentials.
    let fs = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    assert!(validate_replication_destination_secret_namespace(&fs, "team-a").is_ok());
}

#[test]
fn nfs_source_with_empty_server_is_rejected() {
    let src = Source {
        pvc: None,
        pvc_selector: None,
        nfs: Some(NfsVolume {
            server: "  ".into(),
            path: "/export/media".into(),
        }),
        source_path_override: None,
        source_path_strategy: None,
        ..Default::default()
    };
    assert!(matches!(
        validate_source(&src),
        Err(ValidationError::MissingRequiredField { .. })
    ));
}

// --- validate_restore ---

fn restore_with(source: RestoreSource, repo: Option<RepositoryRef>) -> RestoreSpec {
    use crate::common::ObjectRef;
    RestoreSpec {
        repository: repo,
        source,
        // A benign existing-PVC target (target is required, ADR-0005 §9); the
        // populator-specific rules are exercised in dedicated tests.
        target: RestoreTarget::PvcRef(ObjectRef {
            name: "tgt".into(),
            namespace: None,
        }),
        options: None,
        selection: None,
        policy: None,
        credential_projection: None,
        mover: None,
        failure_policy: None,
    }
}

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
        ValidationError::RestoreSourceRepositoryRequired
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

#[test]
fn hooks_are_validated_at_admission_with_actionable_messages() {
    use crate::common::PodSelector;
    use crate::snapshot_policy::{Hooks, HttpRequestHook, WorkloadExecHook};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
    let base: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: data } } ]\n",
    );
    let selector = PodSelector {
        pod_selector: LabelSelector::default(),
        container: None,
    };

    // workloadExec with no command → missing required field, with the path.
    let mut spec = base.clone();
    spec.hooks = Some(Hooks {
        before_snapshot: vec![Hook::WorkloadExec(WorkloadExecHook {
            selector: selector.clone(),
            command: vec![],
            timeout: None,
            continue_on_failure: false,
        })],
        after_snapshot: vec![],
    });
    let errs = validate_backup_config(&spec);
    assert!(
        errs.iter().any(|e| e
            .to_string()
            .contains("spec.hooks.beforeSnapshot[0].workloadExec.command")),
        "{errs:?}"
    );

    // httpRequest: relative URL and an unparseable timeout, both rejected
    // with the fix in the message.
    let mut spec = base.clone();
    spec.hooks = Some(Hooks {
        before_snapshot: vec![],
        after_snapshot: vec![Hook::HttpRequest(HttpRequestHook {
            url: "notifier.tools/fire".into(),
            method: Some("FETCH".into()),
            body: None,
            headers: Vec::new(),
            timeout: Some("soon".into()),
            continue_on_failure: false,
        })],
    });
    let errs = validate_backup_config(&spec);
    let all = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all.contains("http://"), "{all}");

    // A well-formed hook set passes (lowercase method is normalized).
    let mut spec = base;
    spec.hooks = Some(Hooks {
        before_snapshot: vec![Hook::WorkloadExec(WorkloadExecHook {
            selector,
            command: vec!["sh".into(), "-c".into(), "sync".into()],
            timeout: Some("2m".into()),
            continue_on_failure: false,
        })],
        after_snapshot: vec![Hook::HttpRequest(HttpRequestHook {
            url: "https://notifier.tools.svc/fire".into(),
            method: Some("post".into()),
            body: Some("done".into()),
            headers: Vec::new(),
            timeout: Some("30s".into()),
            continue_on_failure: true,
        })],
    });
    assert!(validate_backup_config(&spec).is_empty());
}

/// Build a `SnapshotPolicySpec` whose single `afterSnapshot` hook is an
/// `httpRequest` with the given URL and headers — the fixture for the header
/// admission checks below.
fn http_hook_spec(url: &str, headers: Vec<HttpHeader>) -> SnapshotPolicySpec {
    use crate::snapshot_policy::{Hooks, HttpRequestHook};
    let mut spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: data } } ]\n",
    );
    spec.hooks = Some(Hooks {
        before_snapshot: vec![],
        after_snapshot: vec![Hook::HttpRequest(HttpRequestHook {
            url: url.into(),
            method: None,
            body: None,
            headers,
            timeout: None,
            continue_on_failure: false,
        })],
    });
    spec
}

#[test]
fn http_hook_headers_validate() {
    let hdr = |n: &str, v: &str| HttpHeader {
        name: n.into(),
        value: v.into(),
    };

    let ok = http_hook_spec(
        "https://example/notify",
        vec![hdr("Content-Type", "application/json")],
    );
    assert!(validate_backup_config(&ok).is_empty());

    let bad_name = http_hook_spec("https://example/notify", vec![hdr("Bad Header", "x")]); // space = not a token
    let errs = validate_backup_config(&bad_name);
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("headers[0].name")),
        "{errs:?}"
    );

    let bad_value = http_hook_spec(
        "https://example/notify",
        vec![hdr("X-Api-Key", "line1\nline2")],
    ); // CR/LF injection
    assert!(!validate_backup_config(&bad_value).is_empty());

    let dup = http_hook_spec(
        "https://example/notify",
        vec![hdr("X-K", "a"), hdr("x-k", "b")],
    ); // case-insensitive dup
    assert!(!validate_backup_config(&dup).is_empty());

    // Allowed edges — pin the mirror guarantee's boundaries so a later tightening
    // of the validator can't silently start rejecting values `http` accepts.

    // (a) A HTAB inside a value is valid field-content, not a control char.
    let tab_value = http_hook_spec("https://example/notify", vec![hdr("X-Tab", "a\tb")]);
    assert!(
        validate_backup_config(&tab_value).is_empty(),
        "a tab in a header value must pass: {:?}",
        validate_backup_config(&tab_value)
    );

    // (b) Non-ASCII UTF-8 bytes are all >= 0x20 and never DEL, so they pass —
    // `HeaderValue::from_str` accepts them too.
    let utf8_value = http_hook_spec("https://example/notify", vec![hdr("X-Utf8", "naïve-ütf8")]);
    assert!(
        validate_backup_config(&utf8_value).is_empty(),
        "a non-ASCII UTF-8 header value must pass: {:?}",
        validate_backup_config(&utf8_value)
    );

    // (c) An empty header name is not a token and must be rejected.
    let empty_name = http_hook_spec("https://example/notify", vec![hdr("", "x")]);
    let errs = validate_backup_config(&empty_name);
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("headers[0].name")),
        "an empty header name must be rejected: {errs:?}"
    );

    // (d) The header-name length cap mirrors `http`'s MAX_HEADER_NAME_LEN exactly:
    // 65535 all-token bytes pass; 65536 are rejected at admission (not at runtime).
    let max_name = "x".repeat(65_535);
    let at_cap = http_hook_spec("https://example/notify", vec![hdr(&max_name, "v")]);
    assert!(
        validate_backup_config(&at_cap).is_empty(),
        "a 65535-byte header name must pass: {:?}",
        validate_backup_config(&at_cap)
    );
    let over_name = "x".repeat(65_536);
    let over_cap = http_hook_spec("https://example/notify", vec![hdr(&over_name, "v")]);
    let errs = validate_backup_config(&over_cap);
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("headers[0].name")),
        "a 65536-byte header name must be rejected: {errs:?}"
    );
}

#[test]
fn http_hook_authorization_header_conflicts_with_url_userinfo() {
    let hdr = |n: &str, v: &str| HttpHeader {
        name: n.into(),
        value: v.into(),
    };

    let both = http_hook_spec(
        "https://user:pass@example/notify",
        vec![hdr("Authorization", "Bearer t")],
    );
    let errs = validate_backup_config(&both);
    assert!(
        errs.iter()
            .any(|e| e.to_string().to_lowercase().contains("authorization")),
        "{errs:?}"
    );

    // Either auth source alone is fine.
    assert!(
        validate_backup_config(&http_hook_spec("https://user:pass@example/notify", vec![]))
            .is_empty()
    );
    assert!(
        validate_backup_config(&http_hook_spec(
            "https://example/notify",
            vec![hdr("Authorization", "Bearer t")]
        ))
        .is_empty()
    );
}

#[test]
fn volume_snapshot_class_with_nfs_source_is_rejected() {
    // An NFS source can't be CSI-snapshotted, so an explicit volumeSnapshotClassName
    // alongside it is a config mistake — rejected with an actionable message.
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
             volumeSnapshotClassName: csi-class\n\
             sources: [ { nfs: { server: nas.lan, path: /export/data } } ]\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(msg.contains("spec.volumeSnapshotClassName"), "{msg}");
    assert!(msg.contains("NFS"), "{msg}");

    // A PVC source with a class is fine; an NFS source WITHOUT a class is fine.
    let pvc: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
             volumeSnapshotClassName: csi-class\n\
             sources: [ { pvc: { name: data } } ]\n",
    );
    assert!(validate_backup_config(&pvc).is_empty());
    let nfs: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { nfs: { server: nas.lan, path: /export/data } } ]\n",
    );
    assert!(validate_backup_config(&nfs).is_empty());
}

// --- pvcConsumer is backup-source-only: rejected on Restore AND Maintenance ---

#[test]
fn pvc_consumer_is_forbidden_on_non_backup_kinds() {
    use crate::common::{InheritSecurityContextFrom, MoverSpec, PvcConsumerInherit};

    // The shared guard powers both validate_restore and validate_maintenance.
    let with_consumer = MoverSpec {
        inherit_security_context_from: Some(InheritSecurityContextFrom::PvcConsumer(
            PvcConsumerInherit::default(),
        )),
        ..Default::default()
    };
    let err = forbid_pvc_consumer(&with_consumer, "maintenance", "Use X.").unwrap_err();
    match err {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(
                field,
                "maintenance.mover.inheritSecurityContextFrom.pvcConsumer"
            );
            assert!(reason.contains("backup source"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }

    // workloadSelector and explicit contexts are fine on non-backup kinds.
    let selector_ok = MoverSpec {
        inherit_security_context_from: Some(InheritSecurityContextFrom::WorkloadSelector(
            crate::common::PodSelector {
                pod_selector: Default::default(),
                container: None,
            },
        )),
        ..Default::default()
    };
    assert!(forbid_pvc_consumer(&selector_ok, "restore", "x").is_ok());
    assert!(forbid_pvc_consumer(&MoverSpec::default(), "maintenance", "x").is_ok());
}

// --- the `snapshot` inherit variant is restore-only (variant × kind matrix) ---

/// Helper: a `MoverSpec` carrying one `inheritSecurityContextFrom` variant.
fn mover_with_inherit(i: crate::common::InheritSecurityContextFrom) -> crate::common::MoverSpec {
    crate::common::MoverSpec {
        inherit_security_context_from: Some(i),
        ..Default::default()
    }
}

#[test]
fn forbid_snapshot_inherit_rejects_only_the_snapshot_variant() {
    use crate::common::{
        InheritSecurityContextFrom, MoverSpec, PodSelector, PvcConsumerInherit, SnapshotInherit,
    };

    let err = forbid_snapshot_inherit(
        &mover_with_inherit(InheritSecurityContextFrom::Snapshot(SnapshotInherit {})),
        "snapshotPolicy",
        "restore-only; use pvcConsumer/workloadSelector.",
    )
    .unwrap_err();
    match err {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(
                field,
                "snapshotPolicy.mover.inheritSecurityContextFrom.snapshot"
            );
            assert!(reason.contains("restore-only"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }

    // Every other shape passes through untouched.
    for ok in [
        mover_with_inherit(InheritSecurityContextFrom::WorkloadSelector(PodSelector {
            pod_selector: Default::default(),
            container: None,
        })),
        mover_with_inherit(InheritSecurityContextFrom::PvcConsumer(
            PvcConsumerInherit::default(),
        )),
        MoverSpec::default(),
    ] {
        assert!(forbid_snapshot_inherit(&ok, "maintenance", "x").is_ok());
    }
}

#[test]
fn snapshot_inherit_is_forbidden_on_snapshot_policy() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};
    use crate::snapshot_policy::SnapshotPolicySpec;

    let mut spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n",
    );
    assert!(validate_backup_config(&spec).is_empty(), "baseline valid");
    spec.mover = Some(mover_with_inherit(InheritSecurityContextFrom::Snapshot(
        SnapshotInherit {},
    )));
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .find(|e| {
            matches!(e, ValidationError::InvalidFieldValue { field, .. }
                if field == "snapshotPolicy.mover.inheritSecurityContextFrom.snapshot")
        })
        .map(|e| e.to_string())
        .unwrap_or_else(|| panic!("expected the snapshot-inherit rejection, got: {errs:?}"));
    // What/why/fix: a backup reads the LIVE workload; `snapshot` is restore-only.
    assert!(msg.contains("workloadSelector"), "{msg}");
    assert!(msg.contains("restore-only"), "{msg}");
}

#[test]
fn snapshot_inherit_is_forbidden_on_maintenance() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};
    use crate::maintenance::{MaintenanceSpec, Ownership};

    let mut spec = MaintenanceSpec {
        repository: repo_ref(RepositoryKind::Repository, None),
        schedule: crate::maintenance::default_maintenance_schedule(),
        ownership: Ownership {
            owner: "kopiur/prod/nas".into(),
            owner_aliases: Vec::new(),
            takeover_policy: Default::default(),
        },
        mover: None,
        failure_policy: None,
        credential_projection: None,
    };
    assert!(validate_maintenance(&spec).is_empty(), "baseline valid");
    spec.mover = Some(mover_with_inherit(InheritSecurityContextFrom::Snapshot(
        SnapshotInherit {},
    )));
    let errs = validate_maintenance(&spec);
    let named = errs.iter().any(|e| {
        matches!(e, ValidationError::InvalidFieldValue { field, .. }
            if field == "maintenance.mover.inheritSecurityContextFrom.snapshot")
    });
    assert!(
        named,
        "expected the snapshot-inherit rejection, got: {errs:?}"
    );
}

#[test]
fn snapshot_inherit_on_replication_is_covered_by_the_whole_field_rejection() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};

    // RepositoryReplication rejects `inheritSecurityContextFrom` ENTIRELY
    // (`forbid_inherit`), so the new variant is rejected without a per-variant rule
    // — verified here so the coverage cannot silently regress if that ever changes.
    let err = super::forbid_inherit(
        &mover_with_inherit(InheritSecurityContextFrom::Snapshot(SnapshotInherit {})),
        "RepositoryReplication spec",
        "is not honored by a replication mover",
    )
    .expect_err("the snapshot variant must be caught by the whole-field rejection");
    assert!(
        err.to_string().contains("inheritSecurityContextFrom"),
        "{err}"
    );
}

#[test]
fn snapshot_inherit_is_valid_on_restore_with_every_source() {
    use crate::restore::RestoreSpec;

    // All admission-time source shapes accept the variant: `snapshotRef` reads the
    // CR directly; `fromPolicy`/`identity` (with or without a pinned snapshotID)
    // resolve recorded meta via the controller's CR-catalog search.
    let sources = [
        "source: { snapshotRef: { name: b } }\nrepository: { kind: Repository, name: r }\n",
        "source: { fromPolicy: { name: pg } }\nrepository: { kind: Repository, name: r }\n",
        "source: { identity: { username: u, hostname: h } }\n\
         repository: { kind: Repository, name: r }\n",
        "source: { identity: { username: u, hostname: h, snapshotID: k1 } }\n\
         repository: { kind: Repository, name: r }\n",
    ];
    for src in sources {
        let yaml = format!(
            "{src}target: {{ pvcRef: {{ name: restored }} }}\n\
             mover: {{ inheritSecurityContextFrom: {{ snapshot: {{}} }} }}\n"
        );
        let spec: RestoreSpec = crate::testutil::from_yaml(&yaml);
        assert!(
            validate_restore(&spec).is_ok(),
            "snapshot inherit must be valid with source: {src}"
        );
        assert!(validate_restore_spec(&spec).is_empty(), "{src}");
    }
}

#[test]
fn snapshot_inherit_is_allowed_with_populator_but_live_pod_variants_are_not() {
    use crate::restore::RestoreSpec;

    // `snapshot` needs no live pod at provision time — the recorded identity is
    // resolved in the controller before the Job — so it is the ONE inherit mode
    // valid with `target.populator` (deliberate carve-out).
    let ok: RestoreSpec = crate::testutil::from_yaml(
        "source: { fromPolicy: { name: pg } }\n\
         target: { populator: {} }\n\
         mover: { inheritSecurityContextFrom: { snapshot: {} } }\n",
    );
    assert!(validate_restore(&ok).is_ok());

    // The live-pod variant keeps its populator rejection.
    let selector: RestoreSpec = crate::testutil::from_yaml(
        "source: { fromPolicy: { name: pg } }\n\
         target: { populator: {} }\n\
         mover: { inheritSecurityContextFrom: { workloadSelector: { podSelector: { \
         matchLabels: { app: pg } } } } }\n",
    );
    let err = validate_restore(&selector).unwrap_err();
    assert!(
        matches!(&err, ValidationError::InvalidFieldValue { field, .. }
            if field == "restore.mover.inheritSecurityContextFrom"),
        "got {err:?}"
    );
}

// --- validate_mover: inheritSecurityContextFrom COMBINES with explicit (container / pod) ---

/// `inheritSecurityContextFrom` alongside an explicit `securityContext`/`podSecurityContext`
/// used to be rejected as mutually exclusive. They are adjacent merge layers
/// (`inherited ⊂ explicit`), so the pair is now accepted: the explicit context overrides the
/// inherited one field-wise, fills what the workload does not pin, and stands in alone when
/// inheritance cannot resolve a pod.
///
/// The old rationale — "so the privileged-mover gate runs on exactly one source" — was never
/// true: the gate has always evaluated the merged hardened+moverDefaults+recipe product, which
/// `enforce_security_context_invariants` normalizes first.
#[test]
fn mover_inherit_combines_with_explicit_contexts() {
    use crate::common::ObjectRef;
    use crate::common::{InheritSecurityContextFrom, MoverSpec, PodSelector};
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;

    let inherit = || {
        Some(InheritSecurityContextFrom::WorkloadSelector(PodSelector {
            pod_selector: LabelSelector::default(),
            container: None,
        }))
    };

    // inherit + container securityContext → accepted (explicit overrides the inherited UID).
    let with_container = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        inherit_security_context_from: inherit(),
        ..Default::default()
    };
    assert!(validate_mover(&with_container, "Restore mover").is_ok());

    // inherit + POD securityContext → accepted (e.g. force an fsGroup, inherit the rest).
    let with_pod = MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(1000),
            ..Default::default()
        }),
        inherit_security_context_from: inherit(),
        ..Default::default()
    };
    assert!(validate_mover(&with_pod, "Restore mover").is_ok());

    // …and through the Restore validator, which is where users actually hit it.
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    spec.mover = Some(with_container);
    assert!(validate_restore(&spec).is_ok());

    // inherit alone, and explicit container+pod together, remain fine.
    let inherit_only = MoverSpec {
        inherit_security_context_from: inherit(),
        ..Default::default()
    };
    assert!(validate_mover(&inherit_only, "Restore mover").is_ok());
    let explicit_both = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(validate_mover(&explicit_both, "Restore mover").is_ok());
}

// --- validate_cron ---

#[test]
fn valid_cron_expressions_pass() {
    for expr in ["0 2 * * *", "*/15 * * * *", "0 0 1 1 *", "0 */6 * * *"] {
        assert!(validate_cron(expr).is_ok(), "{expr} should be valid");
    }
}

#[test]
fn jenkins_h_cron_passes_via_placeholder() {
    // H is substituted to 0 for shape-validation; real spread is in jitter.
    assert!(validate_cron("H 2 * * *").is_ok());
    assert!(validate_cron("H H * * *").is_ok());
}

#[test]
fn malformed_cron_is_rejected() {
    for expr in ["not a cron", "99 99 99 99 99", ""] {
        assert!(
            matches!(
                validate_cron(expr),
                Err(ValidationError::InvalidCron { .. })
            ),
            "{expr} should be rejected"
        );
    }
}

#[test]
fn six_and_seven_field_crons_stay_rejected() {
    // The accepted grammar is standard 5-field cron ONLY. croner 3's default
    // parser accepts optional seconds (6 fields) and year (7 fields); kopiur
    // pins both off (jitter::cron_parser) — widening the grammar would bypass
    // substitute_h's positional field math and change scheduling semantics.
    for expr in ["*/30 * * * * *", "0 0 2 * * 1", "0 0 2 * * 1 2030"] {
        assert!(
            matches!(
                validate_cron(expr),
                Err(ValidationError::InvalidCron { .. })
            ),
            "{expr} (6/7-field) should be rejected"
        );
    }
}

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
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: None,
                key: None,
            },
        },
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
    };
    let errs = validate_backup_config(&spec);
    // Both: ClusterRepo namespace forbidden + missing sources.
    assert_eq!(errs.len(), 2);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::ClusterRepoNamespaceForbidden { .. }))
    );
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
            ValidationError::PolicyRepositoryExactlyOne { got: "neither" }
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
            ValidationError::PolicyRepositoryExactlyOne { got: "both" }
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
    let msg = ValidationError::PolicySingleRepositoryRequired.to_string();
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
            ValidationError::PolicyRepositoriesDuplicate { key, first, second } => {
                Some((key.clone(), *first, *second))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected PolicyRepositoriesDuplicate, got {errs:?}"));
    assert_eq!(dup_err, ("Repository//a".to_string(), 0, 2));

    // Same name under DIFFERENT kinds is NOT a duplicate (distinct keys).
    let distinct = policy_spec_yaml(
        "repositories: [ { name: a }, { kind: ClusterRepository, name: a } ]\n",
        "",
    );
    assert!(
        !validate_backup_config(&distinct)
            .iter()
            .any(|e| matches!(e, ValidationError::PolicyRepositoriesDuplicate { .. }))
    );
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
        errs.iter()
            .any(|e| matches!(e, ValidationError::PolicyHooksWithRepositories)),
        "{errs:?}"
    );
    // The refusal points at the supported alternative.
    let msg = ValidationError::PolicyHooksWithRepositories.to_string();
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
        errs.iter()
            .any(|e| matches!(e, ValidationError::ClusterRepoNamespaceForbidden { .. })),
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
    };
    assert!(validate_backup_config(&spec).is_empty());
}

#[test]
fn backup_aggregate_rejects_discovered_delete() {
    let spec = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: None,
        failure_policy: None,
        description: None,
        deletion_policy: Some(DeletionPolicy::Delete),
        on_schedule_delete: None,
        pin: false,
        mover: None,
    };
    let errs = validate_backup(&spec, Some(Origin::Discovered));
    assert_eq!(errs.len(), 1);
    assert!(matches!(
        errs[0],
        ValidationError::DiscoveredMustRetain { .. }
    ));
}

// --- validate_snapshot_tags ---

fn tags_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn snapshot_tags_clean_pass_and_absent_pass() {
    assert!(validate_snapshot_tags(None).is_empty());
    let tags = tags_of(&[("reason", "pre-upgrade"), ("team", "billing")]);
    assert!(validate_snapshot_tags(Some(&tags)).is_empty());
}

#[test]
fn snapshot_tags_reject_empty_key() {
    let tags = tags_of(&[("", "v")]);
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    assert!(msg.contains("spec.tags"), "{msg}");
    assert!(msg.contains("non-empty"), "{msg}");
}

#[test]
fn snapshot_tags_reject_colon_keys_citing_the_first_colon_split() {
    let tags = tags_of(&[("env:prod", "v")]);
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    // What (the key), why (kopia's first-colon split + the duplicate-key create
    // failure it can trip), fix (colon-free key).
    assert!(msg.contains("env:prod"), "{msg}");
    assert!(msg.contains("contains a colon"), "{msg}");
    assert!(msg.contains("without `:`"), "{msg}");
}

#[test]
fn snapshot_tags_reject_reserved_kopiur_prefix() {
    for key in ["kopiur", "kopiur-meta", "kopiurfoo"] {
        let tags = tags_of(&[(key, "v")]);
        let errs = validate_snapshot_tags(Some(&tags));
        assert_eq!(errs.len(), 1, "{key} must be rejected");
        let msg = errs[0].to_string();
        assert!(msg.contains("reserved"), "{msg}");
        assert!(msg.contains(key), "{msg}");
    }
}

#[test]
fn snapshot_tags_reject_oversize_key_and_value() {
    let long_key = "k".repeat(MAX_SNAPSHOT_TAG_KEY_LEN + 1);
    let errs = validate_snapshot_tags(Some(&tags_of(&[(long_key.as_str(), "v")])));
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("63"), "{}", errs[0]);

    let long_value = "v".repeat(MAX_SNAPSHOT_TAG_VALUE_LEN + 1);
    let errs = validate_snapshot_tags(Some(&tags_of(&[("k", long_value.as_str())])));
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("256"), "{}", errs[0]);

    // Exactly at the bounds is fine.
    let max_key = "k".repeat(MAX_SNAPSHOT_TAG_KEY_LEN);
    let max_value = "v".repeat(MAX_SNAPSHOT_TAG_VALUE_LEN);
    assert!(
        validate_snapshot_tags(Some(&tags_of(&[(max_key.as_str(), max_value.as_str())])))
            .is_empty()
    );
}

#[test]
fn snapshot_tags_bound_the_count() {
    let pairs: Vec<(String, String)> = (0..=MAX_SNAPSHOT_TAGS)
        .map(|i| (format!("k{i:02}"), "v".to_string()))
        .collect();
    let tags: BTreeMap<String, String> = pairs.into_iter().collect();
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("10"), "{}", errs[0]);

    let ok: BTreeMap<String, String> = (0..MAX_SNAPSHOT_TAGS)
        .map(|i| (format!("k{i:02}"), "v".to_string()))
        .collect();
    assert!(validate_snapshot_tags(Some(&ok)).is_empty());
}

#[test]
fn snapshot_tags_accumulate_every_problem() {
    let tags = tags_of(&[("a:b", "v"), ("kopiur-x", "v")]);
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 2, "{errs:?}");
}

#[test]
fn backup_aggregate_rejects_reserved_tags() {
    let spec = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: Some(tags_of(&[("kopiur-meta", "{}")])),
        failure_policy: None,
        description: None,
        deletion_policy: None,
        on_schedule_delete: None,
        pin: false,
        mover: None,
    };
    let errs = validate_backup(&spec, Some(Origin::Manual));
    assert!(
        errs.iter().any(|e| e.to_string().contains("reserved")),
        "{errs:?}"
    );
}

// --- validate_backup_on_schedule_delete ---

#[test]
fn discovered_and_adopted_on_schedule_delete_is_rejected_for_either_variant() {
    for origin in [Origin::Discovered, Origin::Adopted, Origin::Replicated] {
        for v in [ScheduleDeletePolicy::Retain, ScheduleDeletePolicy::Delete] {
            let err = validate_backup_on_schedule_delete(origin, Some(v)).unwrap_err();
            match &err {
                ValidationError::DiscoveredCannotSetOnScheduleDelete { origin: o, got } => {
                    assert_eq!(*o, origin.label_value());
                    assert_eq!(got, &format!("{v:?}"));
                }
                other => panic!("expected DiscoveredCannotSetOnScheduleDelete, got {other:?}"),
            }
            // The message names the origin, the field, and the fix.
            let msg = err.to_string();
            assert!(msg.contains(origin.label_value()), "{msg}");
            assert!(msg.contains("onScheduleDelete"), "{msg}");
            assert!(msg.contains("Fix: remove spec.onScheduleDelete"), "{msg}");
        }
        // Absent is fine.
        assert!(validate_backup_on_schedule_delete(origin, None).is_ok());
    }
}

#[test]
fn scheduled_and_manual_accept_on_schedule_delete() {
    for origin in [Origin::Scheduled, Origin::Manual] {
        for v in [
            None,
            Some(ScheduleDeletePolicy::Retain),
            Some(ScheduleDeletePolicy::Delete),
        ] {
            assert!(
                validate_backup_on_schedule_delete(origin, v).is_ok(),
                "{origin:?} + {v:?} should be accepted"
            );
        }
    }
}

#[test]
fn backup_aggregate_rejects_discovered_on_schedule_delete() {
    let spec = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: None,
        failure_policy: None,
        description: None,
        deletion_policy: None,
        on_schedule_delete: Some(ScheduleDeletePolicy::Retain),
        pin: false,
        mover: None,
    };
    let errs = validate_backup(&spec, Some(Origin::Discovered));
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::DiscoveredCannotSetOnScheduleDelete { .. }
    )));
}

#[test]
fn backup_aggregate_with_unparseable_origin_skips_gated_rules_but_not_the_rest() {
    // `None` = the caller could not parse the origin marker. The origin-GATED
    // rules are skipped (the controller's conservative resolution makes the
    // fields inert; refusing would wedge finalizer removal under version
    // skew)…
    let gated_only = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: None,
        failure_policy: None,
        description: None,
        deletion_policy: Some(DeletionPolicy::Delete),
        on_schedule_delete: Some(ScheduleDeletePolicy::Retain),
        pin: false,
        mover: None,
    };
    assert!(validate_backup(&gated_only, None).is_empty());

    // …but the origin-INDEPENDENT rules still run (an empty tag key is
    // invalid for every origin).
    let bad_tags = SnapshotSpec {
        tags: Some(std::collections::BTreeMap::from([(
            String::new(),
            "v".to_string(),
        )])),
        ..gated_only
    };
    assert!(!validate_backup(&bad_tags, None).is_empty());
}

#[test]
fn backup_schedule_aggregate_rejects_bad_cron() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    let spec = SnapshotScheduleSpec {
        policy_ref: Some(PolicyRef {
            name: "c".into(),
            namespace: None,
        }),
        policy_selector: None,
        schedule: ScheduleSpec {
            cron: "totally bad".into(),
            jitter: None,
            timezone: None,
            run_on_create: false,
            suspend: false,
            concurrency_policy: Default::default(),
            starting_deadline_seconds: None,
        },
        failed_jobs_history_limit: None,
        deletion: None,
    };
    let errs = validate_backup_schedule(&spec);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidCron { .. }))
    );
}

#[test]
fn backup_schedule_aggregate_rejects_bad_timezone() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    let spec = SnapshotScheduleSpec {
        policy_ref: Some(PolicyRef {
            name: "c".into(),
            namespace: None,
        }),
        policy_selector: None,
        schedule: ScheduleSpec {
            cron: "0 2 * * *".into(),
            jitter: None,
            timezone: Some("America/Chicgo".into()), // typo'd IANA name
            run_on_create: false,
            suspend: false,
            concurrency_policy: Default::default(),
            starting_deadline_seconds: None,
        },
        failed_jobs_history_limit: None,
        deletion: None,
    };
    let errs = validate_backup_schedule(&spec);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidTimezone { .. })),
        "a typo'd timezone must be rejected at admission: {errs:?}"
    );
}

#[test]
fn backup_schedule_aggregate_rejects_bad_jitter() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    let mk = |jitter: &str| SnapshotScheduleSpec {
        policy_ref: Some(PolicyRef {
            name: "c".into(),
            namespace: None,
        }),
        policy_selector: None,
        schedule: ScheduleSpec {
            cron: "0 2 * * *".into(),
            jitter: Some(jitter.into()),
            timezone: None,
            run_on_create: false,
            suspend: false,
            concurrency_policy: Default::default(),
            starting_deadline_seconds: None,
        },
        failed_jobs_history_limit: None,
        deletion: None,
    };
    // Unparseable / overflowing jitter is rejected at admission rather than silently
    // degrading to no-jitter at reconcile.
    for bad in ["every-hour", "9999999999999999h"] {
        let errs = validate_backup_schedule(&mk(bad));
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field, .. } if field == "spec.schedule.jitter"
            )),
            "jitter {bad:?} must be rejected: {errs:?}"
        );
    }
    // A valid jitter is accepted.
    assert!(validate_backup_schedule(&mk("30m")).is_empty());
}

// --- §10 policyRef XOR policySelector ---

#[test]
fn schedule_requires_exactly_one_policy_target() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
    let base_schedule = || ScheduleSpec {
        cron: "0 2 * * *".into(),
        jitter: None,
        timezone: None,
        run_on_create: false,
        suspend: false,
        concurrency_policy: Default::default(),
        starting_deadline_seconds: None,
    };
    let pref = || {
        Some(PolicyRef {
            name: "pg".into(),
            namespace: None,
        })
    };
    let sel = || Some(LabelSelector::default());

    // Neither → MissingRequiredField.
    let neither = SnapshotScheduleSpec {
        policy_ref: None,
        policy_selector: None,
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
    };
    assert!(matches!(
        validate_schedule_policy_target(&neither),
        Err(ValidationError::MissingRequiredField { .. })
    ));

    // Both → MutuallyExclusive.
    let both = SnapshotScheduleSpec {
        policy_ref: pref(),
        policy_selector: sel(),
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
    };
    assert!(matches!(
        validate_schedule_policy_target(&both),
        Err(ValidationError::MutuallyExclusive { .. })
    ));

    // Exactly one (either form) → ok.
    let only_ref = SnapshotScheduleSpec {
        policy_ref: pref(),
        policy_selector: None,
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
    };
    let only_sel = SnapshotScheduleSpec {
        policy_ref: None,
        policy_selector: sel(),
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
    };
    assert!(validate_schedule_policy_target(&only_ref).is_ok());
    assert!(validate_schedule_policy_target(&only_sel).is_ok());
    // The aggregate validator surfaces the XOR problem too.
    assert!(
        validate_backup_schedule(&neither)
            .iter()
            .any(|e| matches!(e, ValidationError::MissingRequiredField { .. }))
    );
}

// --- validate_repository_maintenance / validate_repository ---

fn repo_spec_with_maintenance(m: Option<RepositoryMaintenanceSpec>) -> RepositorySpec {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{Encryption, SecretKeyRef};
    RepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: None,
                key: None,
            },
        },
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        identity_defaults: None,
        server: None,
        maintenance: m,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
    }
}

#[test]
fn repository_default_managed_maintenance_is_valid() {
    // Absent `maintenance` (default-on) and an empty block both pass.
    assert!(validate_repository(&repo_spec_with_maintenance(None)).is_empty());
    assert!(
        validate_repository(&repo_spec_with_maintenance(Some(
            RepositoryMaintenanceSpec::default()
        )))
        .is_empty()
    );
}

#[test]
fn repository_maintenance_namespace_rejected_on_namespaced_repo() {
    let m = RepositoryMaintenanceSpec {
        namespace: Some("kopia-system".into()),
        ..Default::default()
    };
    let errs = validate_repository(&repo_spec_with_maintenance(Some(m)));
    assert_eq!(
        errs,
        vec![ValidationError::MaintenanceNamespaceOnNamespacedRepo {
            namespace: "kopia-system".into()
        }]
    );
}

#[test]
fn repository_maintenance_namespace_allowed_on_cluster_repo() {
    let m = RepositoryMaintenanceSpec {
        namespace: Some("kopia-system".into()),
        ..Default::default()
    };
    // cluster_scoped = true: the namespace field is the placement selector.
    assert!(validate_repository_maintenance(&m, true).is_empty());
}

#[test]
fn repository_maintenance_bad_override_cron_is_rejected() {
    use crate::common::CronSpec;
    use crate::maintenance::MaintenanceSchedule;
    let m = RepositoryMaintenanceSpec {
        schedule: Some(MaintenanceSchedule {
            quick: CronSpec {
                cron: "totally bad".into(),
                jitter: None,
                timezone: None,
            },
            full: CronSpec {
                cron: "0 3 * * *".into(),
                jitter: None,
                timezone: None,
            },
            timezone: None,
        }),
        ..Default::default()
    };
    let errs = validate_repository_maintenance(&m, false);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidCron { .. }))
    );
}

#[test]
fn cluster_repository_rejects_all_false() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{Encryption, SecretKeyRef};
    let spec = ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        },
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(false),
        identity_defaults: None,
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
    assert!(!validate_cluster_repository(&spec).is_empty());
}

#[test]
fn cluster_repository_rejects_bad_identity_expr() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::IdentityDefaults;
    use crate::common::{Encryption, SecretKeyRef};
    let spec = ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        },
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(true),
        // `namspace` is an out-of-scope typo → rejected at admission (ADR-0004 §5).
        identity_defaults: Some(IdentityDefaults {
            cluster: None,
            hostname_expr: Some("namspace".into()),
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
        errs.iter()
            .any(|e| matches!(e, ValidationError::IdentityExprEval { .. })),
        "expected IdentityExprEval, got {errs:?}"
    );
}

// --- create-time immutability (ADR-0005 §7) -----------------------------

fn repo_spec_create(
    enc_secret: &str,
    splitter: Option<&str>,
    hash: Option<&str>,
    create_enc: Option<&str>,
) -> RepositorySpec {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{CreateBehavior, Encryption, SecretKeyRef};
    RepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: enc_secret.into(),
                namespace: None,
                key: None,
            },
        },
        create: Some(CreateBehavior {
            enabled: true,
            encryption: create_enc.map(String::from),
            splitter: splitter.map(String::from),
            hash: hash.map(String::from),
            ecc: None,
        }),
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
    }
}

#[test]
fn repository_immutability_accepts_unchanged_fields() {
    let old = repo_spec_create("pw", Some("FIXED-4M"), Some("BLAKE2B-256"), Some("AES256"));
    let new = old.clone();
    assert!(validate_repository_immutability(&old, &new).is_empty());
}

#[test]
fn repository_immutability_allows_changed_password_secret_ref() {
    // Renaming/repointing the password Secret is NOT an immutable change: kopia
    // fixes only the resolved password value, never the Secret reference, so a
    // rename with identical content must pass admission (regression: a GitOps
    // Secret rename used to wedge the whole Kustomization).
    let old = repo_spec_create("kopia-creds", None, None, None);
    let new = repo_spec_create("kopia-creds-renamed", None, None, None);
    assert!(
        validate_repository_immutability(&old, &new).is_empty(),
        "changing only the password Secret ref must be allowed"
    );
}

#[test]
fn cluster_repository_immutability_allows_changed_password_secret_ref() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{CreateBehavior, Encryption, SecretKeyRef};
    let mk = |secret: &str| ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: secret.into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        },
        create: Some(CreateBehavior {
            enabled: true,
            encryption: None,
            splitter: Some("FIXED-4M".into()),
            hash: None,
            ecc: None,
        }),
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(true),
        identity_defaults: None,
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
    assert!(
        validate_cluster_repository_immutability(&mk("creds"), &mk("creds-renamed")).is_empty(),
        "changing only the password Secret ref must be allowed"
    );
}

#[test]
fn repository_immutability_rejects_changed_ecc() {
    use crate::common::Ecc;
    let mut old = repo_spec_create("pw", None, None, None);
    let mut new = old.clone();
    if let Some(c) = old.create.as_mut() {
        c.ecc = Some(Ecc {
            algorithm: Some("REED-SOLOMON-CRC32".into()),
            overhead_percent: Some(2),
        });
    }
    if let Some(c) = new.create.as_mut() {
        c.ecc = Some(Ecc {
            algorithm: Some("REED-SOLOMON-CRC32".into()),
            overhead_percent: Some(5), // changed overhead → immutable
        });
    }
    let errs = validate_repository_immutability(&old, &new);
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.ecc".to_string()
    }));
    // Unchanged ECC → no error.
    assert!(validate_repository_immutability(&old, &old.clone()).is_empty());
}

#[test]
fn repository_immutability_rejects_changed_splitter_hash_and_create_encryption() {
    let old = repo_spec_create("pw", Some("FIXED-4M"), Some("BLAKE2B-256"), Some("AES256"));
    let new = repo_spec_create("pw", Some("DYNAMIC"), Some("HMAC-SHA256"), Some("CHACHA20"));
    let errs = validate_repository_immutability(&old, &new);
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.splitter".to_string()
    }));
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.hash".to_string()
    }));
    assert!(errs.contains(&ValidationError::Immutable {
        field: "create.encryption".to_string()
    }));
    // Unchanged encryption secret → no `encryption` immutable error.
    assert!(!errs.contains(&ValidationError::Immutable {
        field: "encryption".to_string()
    }));
}

#[test]
fn repository_immutability_tolerates_absent_create_on_both_sides() {
    // create absent ⇒ no algos pinned; unchanged ⇒ no immutable errors.
    let mut old = repo_spec_create("pw", None, None, None);
    old.create = None;
    let new = old.clone();
    assert!(validate_repository_immutability(&old, &new).is_empty());
}

#[test]
fn cluster_repository_immutability_rejects_changed_splitter() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{CreateBehavior, Encryption, SecretKeyRef};
    let mk = |splitter: &str| ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        },
        create: Some(CreateBehavior {
            enabled: true,
            encryption: None,
            splitter: Some(splitter.into()),
            hash: None,
            ecc: None,
        }),
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(true),
        identity_defaults: None,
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
    let old = mk("FIXED-4M");
    let same = mk("FIXED-4M");
    assert!(validate_cluster_repository_immutability(&old, &same).is_empty());
    let changed = mk("DYNAMIC");
    assert!(
        validate_cluster_repository_immutability(&old, &changed).contains(
            &ValidationError::Immutable {
                field: "create.splitter".to_string()
            }
        )
    );
}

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

// --- §13(d) RepositoryReplication ---

fn replication_spec(
    source: RepositoryRef,
    dest: crate::backend::Backend,
    cron: &str,
) -> RepositoryReplicationSpec {
    use crate::common::CronSpec;
    RepositoryReplicationSpec {
        source_ref: source,
        destination: dest,
        schedule: CronSpec {
            cron: cron.into(),
            jitter: None,
            timezone: None,
        },
        mover: None,
        suspend: false,
        sync: None,
    }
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
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::ClusterRepoNamespaceForbidden { .. }))
    );
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidCron { .. }))
    );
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

// --- validate_catalog_bounds ---

fn catalog(v: serde_json::Value) -> crate::common::CatalogBounds {
    serde_json::from_value(v).expect("CatalogBounds parses")
}

#[test]
fn catalog_bounds_valid_passes_both_scopes() {
    let c = catalog(serde_json::json!({
        "retain": { "perIdentity": 100, "maxAgeDays": 90 },
        "refreshInterval": "5m",
    }));
    assert!(validate_catalog_bounds(&c, false).is_empty());
    assert!(validate_catalog_bounds(&c, true).is_empty());
    // perIdentity: 0 = "materialize nothing" is a legal opt-out.
    let off = catalog(serde_json::json!({ "retain": { "perIdentity": 0 } }));
    assert!(validate_catalog_bounds(&off, false).is_empty());
}

#[test]
fn catalog_refresh_interval_must_parse_and_message_says_how_to_fix() {
    let c = catalog(serde_json::json!({ "refreshInterval": "every-hour" }));
    let errs = validate_catalog_bounds(&c, false);
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    // What failed, why, how to fix — a human acts on this text.
    assert!(msg.contains("catalog.refreshInterval"), "{msg}");
    assert!(msg.contains("every-hour"), "{msg}");
    assert!(msg.contains("30s, 5m, or 1h"), "{msg}");
    assert!(msg.contains("default (1h)"), "{msg}");
}

#[test]
fn catalog_refresh_interval_floor_is_enforced() {
    let c = catalog(serde_json::json!({ "refreshInterval": "5s" }));
    let errs = validate_catalog_bounds(&c, false);
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    assert!(msg.contains("30s minimum"), "{msg}");
    // Exactly the floor is fine.
    let ok = catalog(serde_json::json!({ "refreshInterval": "30s" }));
    assert!(validate_catalog_bounds(&ok, false).is_empty());
}

#[test]
fn catalog_retain_bounds_must_be_enforceable() {
    let c = catalog(serde_json::json!({
        "retain": { "perIdentity": -3, "maxAgeDays": 0 },
    }));
    let errs = validate_catalog_bounds(&c, true);
    assert_eq!(errs.len(), 2);
    let all = errs.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    assert!(
        all.iter().any(|m| m.contains("catalog.retain.perIdentity")),
        "{all:?}"
    );
    assert!(
        all.iter().any(|m| m.contains("catalog.retain.maxAgeDays")),
        "{all:?}"
    );
}

#[test]
fn catalog_fallback_namespace_is_cluster_repository_only() {
    let c = catalog(serde_json::json!({ "fallbackNamespace": "backups" }));
    // Allowed on the cluster-scoped kind…
    assert!(validate_catalog_bounds(&c, true).is_empty());
    // …rejected on a namespaced Repository, with the fix in the message.
    let errs = validate_catalog_bounds(&c, false);
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    assert!(msg.contains("catalog.fallbackNamespace"), "{msg}");
    assert!(msg.contains("ClusterRepository"), "{msg}");
    assert!(msg.contains("remove the field"), "{msg}");
}

#[test]
fn repository_validators_route_catalog_bounds() {
    // The aggregate validators must actually call validate_catalog_bounds with
    // the right scope, or the webhook silently admits what the docs forbid.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
catalog:
  fallbackNamespace: backups
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("catalog.fallbackNamespace")),
        "{errs:?}"
    );

    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
catalog:
  fallbackNamespace: backups
  refreshInterval: bogus
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    // fallbackNamespace is legal here; the bad interval is not.
    assert!(
        !errs
            .iter()
            .any(|e| e.to_string().contains("catalog.fallbackNamespace")),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("catalog.refreshInterval")),
        "{errs:?}"
    );
}

// --- catalog.foreignSnapshots × identityDefaults.cluster ---

#[test]
fn foreign_snapshots_fallback_requires_fallback_namespace() {
    // (b) Fallback with no fallbackNamespace ⇒ rejected.
    let c = catalog(serde_json::json!({ "foreignSnapshots": "Fallback" }));
    let errs = validate_catalog_bounds(&c, true);
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("catalog.foreignSnapshots")
                && e.to_string().contains("fallbackNamespace")),
        "{errs:?}"
    );

    // Fallback + fallbackNamespace set ⇒ accepted by validate_catalog_bounds
    // (the cluster-identity coupling is a separate rule, tested below).
    let c = catalog(serde_json::json!({
        "foreignSnapshots": "Fallback",
        "fallbackNamespace": "backups",
    }));
    assert!(validate_catalog_bounds(&c, true).is_empty());

    // Ignore never needs a fallbackNamespace.
    let c = catalog(serde_json::json!({ "foreignSnapshots": "Ignore" }));
    assert!(validate_catalog_bounds(&c, true).is_empty());
}

#[test]
fn foreign_snapshots_fallback_is_cluster_repository_only() {
    // (c) Fallback on a namespaced Repository (cluster_scoped: false) is
    // rejected, mirroring the fallbackNamespace-is-ClusterRepository-only
    // message (its-own-namespace wording).
    let c = catalog(serde_json::json!({
        "foreignSnapshots": "Fallback",
        "fallbackNamespace": "backups",
    }));
    assert!(validate_catalog_bounds(&c, true).is_empty());

    let errs = validate_catalog_bounds(&c, false);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .find(|m| m.contains("catalog.foreignSnapshots"))
        .unwrap_or_else(|| panic!("expected a foreignSnapshots error: {errs:?}"));
    assert!(msg.contains("its own namespace"), "{msg}");
    assert!(msg.contains("Ignore or omit"), "{msg}");

    // Ignore is fine on a namespaced Repository.
    let c = catalog(serde_json::json!({ "foreignSnapshots": "Ignore" }));
    assert!(validate_catalog_bounds(&c, false).is_empty());
}

#[test]
fn foreign_snapshots_unknown_variant_is_rejected() {
    let value: serde_json::Value = serde_saphyr::from_str("foreignSnapshots: Delete\n").unwrap();
    assert!(
        serde_json::from_value::<crate::common::CatalogBounds>(value).is_err(),
        "an unknown foreignSnapshots variant must be rejected"
    );
}

#[test]
fn foreign_snapshots_requires_a_cluster_identity_on_both_kinds() {
    // (a) foreignSnapshots set + no cluster identity ⇒ rejected on BOTH kinds,
    // with a kind-neutral message (never claims a field doesn't exist).
    let errs = validate_foreign_snapshots_cluster_coupling(
        Some(&catalog(
            serde_json::json!({ "foreignSnapshots": "Ignore" }),
        )),
        None,
    );
    assert_eq!(errs.len(), 1);
    assert!(matches!(
        errs[0],
        ValidationError::ForeignSnapshotsRequiresCluster
    ));
    let msg = errs[0].to_string();
    assert!(msg.contains("needs identityDefaults.cluster"), "{msg}");

    // Empty-string cluster behaves like unset (matches classify_hostname's own rule).
    let errs = validate_foreign_snapshots_cluster_coupling(
        Some(&catalog(
            serde_json::json!({ "foreignSnapshots": "Ignore" }),
        )),
        Some(""),
    );
    assert_eq!(errs.len(), 1);

    // A real cluster identity clears rule (a) (and there's no fallbackNamespace, so (d) is inert).
    let errs = validate_foreign_snapshots_cluster_coupling(
        Some(&catalog(
            serde_json::json!({ "foreignSnapshots": "Ignore" }),
        )),
        Some("east"),
    );
    assert!(errs.is_empty(), "{errs:?}");

    // No catalog at all ⇒ nothing to validate.
    assert!(validate_foreign_snapshots_cluster_coupling(None, None).is_empty());
    assert!(validate_foreign_snapshots_cluster_coupling(None, Some("east")).is_empty());
}

#[test]
fn foreign_snapshots_choice_required_when_cluster_and_fallback_namespace_both_set() {
    // (d) cluster + fallbackNamespace set but foreignSnapshots ABSENT ⇒ rejected.
    let c = catalog(serde_json::json!({ "fallbackNamespace": "backups" }));
    let errs = validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east"));
    assert_eq!(errs.len(), 1);
    assert!(matches!(
        errs[0],
        ValidationError::ForeignSnapshotsChoiceRequired
    ));

    // Explicit Ignore accepted.
    let c = catalog(serde_json::json!({
        "fallbackNamespace": "backups",
        "foreignSnapshots": "Ignore",
    }));
    assert!(validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east")).is_empty());

    // Explicit Fallback accepted.
    let c = catalog(serde_json::json!({
        "fallbackNamespace": "backups",
        "foreignSnapshots": "Fallback",
    }));
    assert!(validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east")).is_empty());

    // No fallbackNamespace ⇒ rule (d) does not apply even with a cluster identity.
    let c = catalog(serde_json::json!({}));
    assert!(validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east")).is_empty());
}

#[test]
fn repository_validators_route_foreign_snapshots_cluster_coupling() {
    // The aggregate validators must actually call
    // validate_foreign_snapshots_cluster_coupling, or the webhook silently
    // admits what the docs forbid.

    // A namespaced Repository with no identityDefaults set — any
    // foreignSnapshots is rejected via the generic, kind-neutral message.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::ForeignSnapshotsRequiresCluster)),
        "{errs:?}"
    );

    // M5: a namespaced Repository WITH identityDefaults.cluster set — Ignore is
    // now legal, exactly like a ClusterRepository with a cluster identity.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
identityDefaults:
  cluster: east
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        !errs
            .iter()
            .any(|e| matches!(e, ValidationError::ForeignSnapshotsRequiresCluster)),
        "{errs:?}"
    );

    // A ClusterRepository with no identityDefaults.cluster: same rejection.
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::ForeignSnapshotsRequiresCluster)),
        "{errs:?}"
    );

    // With identityDefaults.cluster set, foreignSnapshots is legal.
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
identityDefaults:
  cluster: east
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        !errs
            .iter()
            .any(|e| matches!(e, ValidationError::ForeignSnapshotsRequiresCluster)),
        "{errs:?}"
    );

    // Cluster + fallbackNamespace set but foreignSnapshots absent ⇒ (d) fires
    // through the aggregate validator too.
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
identityDefaults:
  cluster: east
catalog:
  fallbackNamespace: backups
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::ForeignSnapshotsChoiceRequired)),
        "{errs:?}"
    );

    // Fallback on a namespaced Repository: rejected both by rule (a) (no
    // cluster identity at all) AND rule (c) (Fallback is ClusterRepository-only).
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
catalog:
  foreignSnapshots: Fallback
  fallbackNamespace: backups
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::ForeignSnapshotsRequiresCluster)),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("its own namespace")),
        "{errs:?}"
    );

    // M5: Fallback on a namespaced Repository WITH a cluster identity set — rule
    // (a) no longer fires (there IS a cluster identity now), but rule (c)
    // (Fallback is ClusterRepository-only) still rejects it. Unchanged by M5.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
identityDefaults:
  cluster: east
catalog:
  foreignSnapshots: Fallback
  fallbackNamespace: backups
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        !errs
            .iter()
            .any(|e| matches!(e, ValidationError::ForeignSnapshotsRequiresCluster)),
        "rule (a) must not fire once a cluster identity is set: {errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("its own namespace")),
        "rule (c) must still reject Fallback on a namespaced Repository: {errs:?}"
    );
}

// --- scheduleDefaults.timezone (GitHub #174 item 3) ---

#[test]
fn repository_rejects_bad_schedule_defaults_timezone() {
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
scheduleDefaults:
  timezone: America/Chicgo
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidTimezone { .. })),
        "a typo'd scheduleDefaults.timezone must be rejected at admission: {errs:?}"
    );
}

#[test]
fn repository_accepts_valid_schedule_defaults_timezone() {
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
scheduleDefaults:
  timezone: America/New_York
"#,
    );
    assert!(validate_repository(&repo).is_empty());
}

#[test]
fn cluster_repository_rejects_bad_schedule_defaults_timezone() {
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
scheduleDefaults:
  timezone: America/Chicgo
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidTimezone { .. })),
        "a typo'd scheduleDefaults.timezone must be rejected at admission: {errs:?}"
    );
}

#[test]
fn cluster_repository_accepts_valid_schedule_defaults_timezone() {
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
scheduleDefaults:
  timezone: America/New_York
"#,
    );
    assert!(validate_cluster_repository(&crepo).is_empty());
}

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

// --- validate_server (spec.server) ---

use crate::server::{InsecureAuth, ServerAuth, ServerService, ServerSpec, ServiceType};

#[test]
fn server_insecure_without_ack_is_rejected() {
    let server = ServerSpec {
        auth: Some(ServerAuth::Insecure(InsecureAuth {
            acknowledge_insecure: false,
        })),
        ..Default::default()
    };
    assert_eq!(
        validate_server(&server, RepositoryMode::ReadWrite),
        vec![ValidationError::InsecureServerNotAcknowledged]
    );
}

#[test]
fn server_insecure_with_ack_is_ok() {
    let server = ServerSpec {
        auth: Some(ServerAuth::Insecure(InsecureAuth {
            acknowledge_insecure: true,
        })),
        ..Default::default()
    };
    assert!(validate_server(&server, RepositoryMode::ReadWrite).is_empty());
}

#[test]
fn server_generate_and_default_are_ok() {
    assert!(validate_server(&ServerSpec::default(), RepositoryMode::ReadWrite).is_empty());
    let server = ServerSpec {
        auth: Some(ServerAuth::Generate(Default::default())),
        service: Some(ServerService {
            r#type: ServiceType::NodePort,
            port: Some(30515),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(validate_server(&server, RepositoryMode::ReadWrite).is_empty());
}

#[test]
fn server_port_zero_is_rejected() {
    let server = ServerSpec {
        service: Some(ServerService {
            port: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        validate_server(&server, RepositoryMode::ReadWrite),
        vec![ValidationError::InvalidServerPort { port: 0 }]
    );
}

#[test]
fn server_read_only_false_on_read_only_repo_is_rejected() {
    // Contradictory: a ReadOnly repository cannot serve a writable UI.
    let server = ServerSpec {
        read_only: Some(false),
        ..Default::default()
    };
    let errs = validate_server(&server, RepositoryMode::ReadOnly);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(matches!(
        &errs[0],
        ValidationError::InvalidFieldValue { field, .. } if field == "server.readOnly"
    ));
    // The same field on a ReadWrite repo (the opt-in) is fine, as is omitting it.
    assert!(validate_server(&server, RepositoryMode::ReadWrite).is_empty());
    let on = ServerSpec {
        read_only: Some(true),
        ..Default::default()
    };
    assert!(validate_server(&on, RepositoryMode::ReadOnly).is_empty());
    assert!(validate_server(&ServerSpec::default(), RepositoryMode::ReadOnly).is_empty());
}

#[test]
fn cluster_repository_server_requires_namespace() {
    // A blank `server.namespace` on a ClusterRepository is rejected (cluster-scoped
    // resources have no implicit namespace). Built the cluster's way (YAML → typed)
    // so the test is robust to unrelated spec fields.
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /r
encryption:
  passwordSecretRef:
    name: s
    namespace: kopia-system
allowedNamespaces:
  all: true
server:
  namespace: "  "
"#,
    );
    let errs = validate_cluster_repository(&spec);
    assert!(errs.contains(&ValidationError::ServerNamespaceRequired));
}

// --- resource requests <= limits (kube_quantity comparison) ---

mod resource_invariants {
    use super::*;
    use k8s_openapi::apimachinery::pkg::api::resource::Quantity;

    fn resources(reqs: &[(&str, &str)], lims: &[(&str, &str)]) -> ResourceRequirements {
        let map = |kv: &[(&str, &str)]| {
            let m: BTreeMap<String, Quantity> = kv
                .iter()
                .map(|(k, v)| (k.to_string(), Quantity(v.to_string())))
                .collect();
            if m.is_empty() { None } else { Some(m) }
        };
        ResourceRequirements {
            requests: map(reqs),
            limits: map(lims),
            claims: None,
        }
    }

    #[test]
    fn request_exceeding_limit_is_rejected_across_units() {
        // 1Gi request vs 512Mi limit — the comparison must span binary suffixes.
        let r = resources(&[("memory", "1Gi")], &[("memory", "512Mi")]);
        let err = validate_resources(&r, "SnapshotPolicy mover").unwrap_err();
        match err {
            ValidationError::InvalidFieldValue { field, reason } => {
                assert!(field.contains("resources.requests.memory"), "{field}");
                assert!(reason.contains("exceeds limit"), "{reason}");
            }
            other => panic!("expected InvalidFieldValue, got {other:?}"),
        }
    }

    #[test]
    fn cpu_millicpu_vs_whole_is_compared_correctly() {
        // 2 (cores) request vs 500m limit → request exceeds.
        assert!(validate_resources(&resources(&[("cpu", "2")], &[("cpu", "500m")]), "m").is_err());
        // 250m request vs 1 limit → fine.
        assert!(validate_resources(&resources(&[("cpu", "250m")], &[("cpu", "1")]), "m").is_ok());
    }

    #[test]
    fn request_within_limit_is_ok() {
        let r = resources(&[("memory", "256Mi")], &[("memory", "512Mi")]);
        assert!(validate_resources(&r, "m").is_ok());
    }

    #[test]
    fn missing_limit_for_a_request_is_not_flagged() {
        // requests without a matching limit is valid (the limit is "unbounded").
        let r = resources(&[("memory", "1Gi")], &[("cpu", "1")]);
        assert!(validate_resources(&r, "m").is_ok());
    }

    #[test]
    fn unparseable_quantity_is_skipped_never_a_false_reject() {
        // Best-effort: a garbage quantity must not cause a (wrong) rejection.
        let r = resources(&[("memory", "not-a-quantity")], &[("memory", "512Mi")]);
        assert!(validate_resources(&r, "m").is_ok());
    }
}

// --- failurePolicy positivity ---

#[test]
fn failure_policy_rejects_non_positive_and_negative_fields() {
    let bad_deadline = FailurePolicy {
        active_deadline_seconds: Some(0),
        ..Default::default()
    };
    assert!(validate_failure_policy(&bad_deadline, "Snapshot").is_err());

    let bad_grace = FailurePolicy {
        pod_startup_deadline_seconds: Some(-5),
        ..Default::default()
    };
    assert!(validate_failure_policy(&bad_grace, "Snapshot").is_err());

    let bad_backoff = FailurePolicy {
        backoff_limit: Some(-1),
        ..Default::default()
    };
    assert!(validate_failure_policy(&bad_backoff, "Snapshot").is_err());

    let good = FailurePolicy {
        backoff_limit: Some(2),
        active_deadline_seconds: Some(7200),
        pod_startup_deadline_seconds: Some(300),
    };
    assert!(validate_failure_policy(&good, "Snapshot").is_ok());
    // backoffLimit: 0 (no retries) is valid.
    assert!(
        validate_failure_policy(
            &FailurePolicy {
                backoff_limit: Some(0),
                ..Default::default()
            },
            "Snapshot"
        )
        .is_ok()
    );
}

#[test]
fn repository_health_rejects_negative_threshold_but_allows_zero() {
    // Negative is nonsensical → rejected with an actionable message.
    let bad = RepositoryHealthSpec {
        index_blob_warn_threshold: Some(-1),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&bad), "Repository").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("indexBlobWarnThreshold"),
        "names the field: {msg}"
    );
    assert!(msg.contains(">= 0"), "explains the constraint: {msg}");

    // 0 (disable sentinel) and a positive threshold are valid; absent is valid.
    assert!(
        validate_repository_health(
            Some(&RepositoryHealthSpec {
                index_blob_warn_threshold: Some(0),
                ..Default::default()
            }),
            "Repository"
        )
        .is_ok()
    );
    assert!(
        validate_repository_health(
            Some(&RepositoryHealthSpec {
                index_blob_warn_threshold: Some(2000),
                ..Default::default()
            }),
            "ClusterRepository"
        )
        .is_ok()
    );
    assert!(validate_repository_health(None, "Repository").is_ok());
}

#[test]
fn repository_health_probe_interval_and_threshold_are_validated() {
    use crate::repository::RepositoryHealthProbeSpec;

    // Unparseable interval → rejected, names the field.
    let bad = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            interval: Some("every-hour".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&bad), "Repository").unwrap_err();
    assert!(err.to_string().contains("health.probe.interval"), "{err}");

    // Below the 30s floor → rejected.
    let too_fast = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            interval: Some("5s".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&too_fast), "ClusterRepository").unwrap_err();
    assert!(err.to_string().contains("30s minimum"), "{err}");

    // failureThreshold < 1 → rejected.
    let bad_threshold = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            failure_threshold: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&bad_threshold), "Repository").unwrap_err();
    assert!(err.to_string().contains("failureThreshold"), "{err}");

    // Valid probe (or omitted interval/threshold) is accepted.
    let ok = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            enabled: Some(true),
            interval: Some("30s".to_string()),
            failure_threshold: Some(3),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(validate_repository_health(Some(&ok), "Repository").is_ok());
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

// --- staging validation ---

#[test]
fn backup_config_validates_staging_timeout() {
    // Valid Go-duration timeouts are accepted — including "0" (wait indefinitely).
    for t in ["10m", "1h", "0", "0s"] {
        let ok: SnapshotPolicySpec = crate::testutil::from_yaml(&format!(
            "repository: {{ kind: Repository, name: r }}\n\
             sources: [ {{ pvc: {{ name: data }} }} ]\n\
             staging: {{ timeout: {t:?} }}\n"
        ));
        assert!(
            validate_backup_config(&ok).is_empty(),
            "timeout {t:?} must be accepted: {:?}",
            validate_backup_config(&ok)
        );
    }

    // Absent staging / absent timeout are both fine (runtime default applies).
    let absent: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: {}\n",
    );
    assert!(validate_backup_config(&absent).is_empty());

    // Unparseable timeout → rejected, names the field, message says what/why/fix.
    let bad: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { timeout: every-hour }\n",
    );
    let errs = validate_backup_config(&bad);
    let err = errs
        .iter()
        .find(|e| matches!(
            e, ValidationError::InvalidFieldValue { field, .. } if field == "spec.staging.timeout"
        ))
        .unwrap_or_else(|| panic!("expected spec.staging.timeout rejection, got {errs:?}"));
    let msg = err.to_string();
    assert!(msg.contains("Go-style duration"), "{msg}");
    assert!(msg.contains("default (10m)"), "{msg}");
}

// --- preflight validation ---

#[test]
fn backup_config_validates_preflight() {
    // Valid preflight is accepted.
    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  timeout: 10m\n  checks:\n\
         \x20   - { name: a, expr: \"repository.ready\" }\n\
         \x20   - { name: b, expr: \"maintenance.hasRun\" }\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );

    // Bad timeout → rejected, names the field.
    let bad_to: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  timeout: every-hour\n  checks: [ { name: a, expr: \"repository.ready\" } ]\n",
    );
    assert!(
        validate_backup_config(&bad_to).iter().any(|e| matches!(
            e, ValidationError::InvalidFieldValue { field, .. } if field == "spec.preflight.timeout"
        )),
        "{:?}",
        validate_backup_config(&bad_to)
    );

    // Duplicate check name → rejected.
    let dup: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  checks:\n\
         \x20   - { name: same, expr: \"repository.ready\" }\n\
         \x20   - { name: same, expr: \"maintenance.hasRun\" }\n",
    );
    assert!(
        validate_backup_config(&dup).iter().any(|e| matches!(
            e, ValidationError::InvalidFieldValue { field, .. } if field.starts_with("spec.preflight.checks[")
        )),
        "{:?}",
        validate_backup_config(&dup)
    );

    // Bad expr (out-of-scope variable) → rejected.
    let bad_expr: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  checks: [ { name: a, expr: \"bogus > 0\" } ]\n",
    );
    assert!(
        validate_backup_config(&bad_expr)
            .iter()
            .any(|e| matches!(e, ValidationError::PreflightExprEval { .. })),
        "{:?}",
        validate_backup_config(&bad_expr)
    );
}

#[test]
fn backup_config_validates_verification() {
    // New nested-quick shape is accepted.
    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\", jitter: 30m }\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );

    // GitHub #174: a re-applied OLD flat shape (`quick: { cron: ... }`) decodes with
    // schedule: None, and must be rejected with an actionable pointer to the move —
    // NOT a cryptic structural error. Assert the field AND the message text.
    let old_shape: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick: { cron: \"0 4 * * *\", jitter: 30m }\n",
    );
    let errs = validate_backup_config(&old_shape);
    let quick_err = errs
        .iter()
        .find_map(|e| match e {
            ValidationError::InvalidFieldValue { field, reason }
                if field == "spec.verification.quick.schedule" =>
            {
                Some(reason)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a quick.schedule rejection, got: {errs:?}"));
    assert!(
        quick_err.contains("verification.quick.schedule.cron")
            && quick_err.contains("move your cron/jitter/timezone fields under `schedule:`"),
        "message must name the move actionably, got: {quick_err:?}"
    );

    // A bad cron under the new schedule is still rejected (the schedule is validated).
    let bad_cron: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick:\n    schedule: { cron: \"not a cron\" }\n",
    );
    assert!(
        validate_backup_config(&bad_cron)
            .iter()
            .any(|e| matches!(e, ValidationError::InvalidCron { .. })),
        "{:?}",
        validate_backup_config(&bad_cron)
    );

    // Quick entirely absent ⇒ no verification error (quick is opt-in).
    let no_quick: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  deep:\n    schedule: { cron: \"0 5 * * 0\" }\n",
    );
    assert!(
        validate_backup_config(&no_quick).is_empty(),
        "{:?}",
        validate_backup_config(&no_quick)
    );
}

#[test]
fn backup_config_validates_verification_tuning_knobs() {
    // Zero is rejected for the count knobs (>= 1) on both tiers.
    for (yaml, field) in [
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    parallel: 0\n",
            "SnapshotPolicy spec.verification.quick.parallel",
        ),
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    fileParallelism: 0\n",
            "SnapshotPolicy spec.verification.quick.fileParallelism",
        ),
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    fileQueueLength: 0\n",
            "SnapshotPolicy spec.verification.quick.fileQueueLength",
        ),
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  deep:\n    schedule: { cron: \"0 5 * * 0\" }\n    parallel: 0\n",
            "SnapshotPolicy spec.verification.deep.parallel",
        ),
    ] {
        let spec: SnapshotPolicySpec = crate::testutil::from_yaml(yaml);
        let errs = validate_backup_config(&spec);
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field: f, .. } if f == field
            )),
            "expected a rejection of {field}, got: {errs:?}"
        );
    }

    // maxErrors: 0 is kopia's own default ("stop at first error") — unconstrained,
    // never rejected.
    let max_errors_zero: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    maxErrors: 0\n",
    );
    assert!(
        validate_backup_config(&max_errors_zero).is_empty(),
        "{:?}",
        validate_backup_config(&max_errors_zero)
    );

    // Positive values on all knobs are accepted.
    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  \
           quick:\n    schedule: { cron: \"0 4 * * *\" }\n    parallel: 2\n    \
             fileParallelism: 4\n    fileQueueLength: 100\n    maxErrors: 1\n  \
           deep:\n    schedule: { cron: \"0 5 * * 0\" }\n    parallel: 2\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );
}

#[test]
fn backup_config_rejects_zero_upload_limit_mb() {
    // M4 flag sweep (issue #216 category sweep): `upload.limitMb` is a count
    // knob (require_min, same shared validator as the M2/M3 sweeps).
    let zero: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         upload:\n  limitMb: 0\n",
    );
    let errs = validate_backup_config(&zero);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field == "SnapshotPolicy spec.upload.limitMb"
        )),
        "expected a limitMb rejection, got: {errs:?}"
    );

    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         upload:\n  limitMb: 100\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );

    // Absent ⇒ no error (limitMb is opt-in).
    let absent: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n",
    );
    assert!(validate_backup_config(&absent).is_empty());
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
            matches!(err, ValidationError::IdentityComponentInvalid { .. }),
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
        matches!(err, ValidationError::ClusterNameInvalid { .. }),
        "{err:?}"
    );
}

#[test]
fn cluster_name_rejects_empty() {
    let err = validate_cluster_name("").unwrap_err();
    assert!(matches!(err, ValidationError::ClusterNameInvalid { .. }));
}

#[test]
fn cluster_name_rejects_uppercase() {
    let err = validate_cluster_name("East").unwrap_err();
    assert!(matches!(err, ValidationError::ClusterNameInvalid { .. }));
}

#[test]
fn cluster_name_rejects_leading_and_trailing_dash() {
    for v in ["-east", "east-"] {
        let err = validate_cluster_name(v).unwrap_err();
        assert!(
            matches!(err, ValidationError::ClusterNameInvalid { .. }),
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
        ValidationError::ClusterNameInvalid { reason, .. } => {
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
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        },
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
        errs.iter()
            .any(|e| matches!(e, ValidationError::ClusterNameInvalid { .. })),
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
        errs.iter()
            .any(|e| matches!(e, ValidationError::ClusterNameInvalid { .. })),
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
        errs.iter()
            .any(|e| matches!(e, ValidationError::IdentityExprEval { .. })),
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
                .any(|e| matches!(e, ValidationError::IdentityComponentInvalid { field, .. } if field == "spec.identity.username")),
            "{errs:?}"
        );
    assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::IdentitySourcePathInvalid { field, .. } if field == "spec.sources[0].sourcePathOverride")),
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
        matches!(&err, Some(ValidationError::RepositoryIdentityWouldFork { consumers: c }) if c == &consumers),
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

// --- validate_access_modes (shared: staging + restore target) ---

#[test]
fn access_modes_accept_canonical_unique_lists() {
    use crate::common::PvcAccessMode as M;
    assert!(validate_access_modes("f", &[]).is_empty());
    assert!(validate_access_modes("f", &[M::ReadOnlyMany]).is_empty());
    assert!(validate_access_modes("f", &[M::ReadWriteOnce, M::ReadWriteMany]).is_empty());
    // RWOP alone is exactly what the apiserver allows.
    assert!(validate_access_modes("f", &[M::ReadWriteOncePod]).is_empty());
}

#[test]
fn access_modes_reject_unknown_with_the_value_and_valid_set_quoted() {
    use crate::common::PvcAccessMode as M;
    let errs = validate_access_modes(
        "spec.staging.accessModes",
        &[M::Unknown("ReadWriteOnze".into())],
    );
    assert_eq!(errs.len(), 1, "{errs:?}");
    let msg = errs[0].to_string();
    assert!(msg.contains("spec.staging.accessModes[0]"), "{msg}");
    assert!(
        msg.contains("ReadWriteOnze"),
        "the bad value must be quoted: {msg}"
    );
    assert!(
        msg.contains("ReadWriteOnce") && msg.contains("ReadWriteOncePod"),
        "the valid set must be listed: {msg}"
    );
}

#[test]
fn access_modes_reject_duplicates_and_rwop_combinations() {
    use crate::common::PvcAccessMode as M;
    let errs = validate_access_modes("f", &[M::ReadWriteOnce, M::ReadWriteOnce]);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].to_string().contains("duplicate"), "{errs:?}");

    // The apiserver invariant: RWOP must be the sole mode — caught at admission
    // instead of wedging the first run in a PVC-create retry loop.
    let errs = validate_access_modes("f", &[M::ReadWriteOncePod, M::ReadOnlyMany]);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].to_string().contains("ReadWriteOncePod"), "{errs:?}");
}

// --- validate_staging: staged-PVC overrides need a staged PVC to act on ---

#[test]
fn staging_overrides_accepted_for_snapshot_and_clone_pvc_sources() {
    for method in ["Snapshot", "Clone"] {
        let spec: SnapshotPolicySpec = crate::testutil::from_yaml(&format!(
            "repository: {{ kind: Repository, name: r }}\n\
             copyMethod: {method}\n\
             sources: [ {{ pvc: {{ name: data }} }} ]\n\
             staging: {{ storageClassName: cephfs-shallow, accessModes: [ReadOnlyMany] }}\n"
        ));
        assert!(
            validate_backup_config(&spec).is_empty(),
            "{method} + overrides must be valid"
        );
    }
}

#[test]
fn staging_overrides_rejected_for_direct_copy_method() {
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Direct\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { storageClassName: cephfs-shallow }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(msg.contains("spec.staging.storageClassName"), "{msg}");
    assert!(msg.contains("Direct"), "{msg}");
    assert!(
        msg.contains("Snapshot/Clone"),
        "the fix must be named: {msg}"
    );

    // Direct + a bare staging.timeout stays admitted (pre-existing leniency:
    // tightening it would reject persisted objects on re-apply).
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Direct\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { timeout: 5m }\n",
    );
    assert!(validate_backup_config(&spec).is_empty());
}

#[test]
fn staging_overrides_rejected_for_nfs_but_honored_for_pvc_selector_sources() {
    // NFS is read directly, never staged.
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { nfs: { server: nas.lan, path: /export/data } } ]\n\
         staging: { accessModes: [ReadOnlyMany] }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(msg.contains("spec.staging.accessModes"), "{msg}");
    assert!(msg.contains("NFS"), "{msg}");

    // A pvcSelector source used to be rejected here for "not being CSI-staged".
    // That was only true because the selector was never implemented (#346): each
    // expanded member is now an ordinary single-PVC Snapshot and stages exactly
    // like one, so the override applies to every member and must be ACCEPTED.
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } } } ]\n\
         groupBy: None\n\
         staging: { storageClassName: cephfs-shallow }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !msg.contains("staging"),
        "a selector source now stages per member: {msg}"
    );
}

#[test]
fn a_source_path_override_on_a_selector_stays_admissible() {
    // #456 review: refusing this combination parked a configuration that
    // genuinely works. A pure validator cannot see how many PVCs the selector
    // currently matches, and the two cases are not the same:
    //
    //  * ONE matched PVC: the override wins, there is no path COLLISION for
    //    `expand_sources` to refuse, the backup is minted and real snapshots
    //    exist at that path. A working single-volume policy with a custom path.
    //  * TWO OR MORE: `expand_sources` refuses the RUN (its collision check),
    //    so no further snapshot is minted. The signal there is the refused
    //    backup, not verification: a policy that WAS working still has
    //    snapshots at that path, so verification keeps passing (it fails only
    //    where the path never received a backup).
    //
    // Refusing both would have parked the whole policy on upgrade —
    // `reconcile_inner` validates first and returns on the first error, so
    // retention pruning, adoption, status and the repository summary would stop
    // too. The run-time refusal already catches the broken case, loudly, at the
    // moment it becomes broken.
    let source: Source = crate::testutil::from_yaml(
        "pvcSelector: { labelSelector: { matchLabels: { app: pg } } }\nsourcePathOverride: /data\n",
    );
    assert!(
        validate_source(&source).is_ok(),
        "a selector + sourcePathOverride must stay admissible: it works for one matched PVC"
    );
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         groupBy: None\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } }, \
                      sourcePathOverride: /data } ]\n",
    );
    assert!(
        validate_backup_config(&spec).is_empty(),
        "admission must not park such a policy: {:?}",
        validate_backup_config(&spec)
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_one_pvc_selector_with_an_override_expands_to_that_override_path() {
    // The working case, end to end on the pure kernel: ONE matched PVC, so no
    // collision, and the member's kopia source path IS the override — which is
    // what the backup writes and therefore what verification must check.
    use crate::expand::{effective_source, expand_sources, strategy_for};
    use crate::snapshot::PvcTargetRef;
    let policy: crate::SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "apps" },
        "spec": {
            "repository": { "name": "r" },
            "groupBy": "None",
            "sources": [{
                "pvcSelector": { "labelSelector": { "matchLabels": { "app": "pg" } } },
                "sourcePathOverride": "/data",
            }],
        },
    }))
    .expect("typed policy");
    let matched = std::collections::BTreeMap::from([(
        0usize,
        vec![PvcTargetRef {
            namespace: "apps".into(),
            name: "only".into(),
        }],
    )]);
    let members = expand_sources(&policy, "pg-1", &matched)
        .expect("one matched PVC cannot collide with itself")
        .expect("a selector policy expands");
    assert_eq!(members.len(), 1);
    let eff = effective_source(&policy, Some(&members[0].source)).expect("effective");
    assert_eq!(
        eff.kopia_source_path(strategy_for(&policy.spec.sources[eff.index]))
            .as_deref(),
        Some("/data"),
        "the override wins over the strategy, so this is the path the backup writes"
    );

    // Add a SECOND matching PVC and the same expansion is refused — both would
    // land on `/data`, merging two volumes' histories into one stream.
    let matched = std::collections::BTreeMap::from([(
        0usize,
        vec![
            PvcTargetRef {
                namespace: "apps".into(),
                name: "one".into(),
            },
            PvcTargetRef {
                namespace: "apps".into(),
                name: "two".into(),
            },
        ],
    )]);
    let err = expand_sources(&policy, "pg-1", &matched)
        .expect_err("two members on one path must be refused at run time");
    let msg = err.to_string();
    assert!(msg.contains("/data"), "{msg}");
    // The remedy must be the one that actually applies. `sourcePathStrategy` is
    // NEVER consulted while an override is set (the override wins at
    // `kopia_source_path`'s first branch), so "set sourcePathStrategy:
    // PvcNamespacedName" — the message for a strategy-derived collision —
    // would be a fix that changes nothing.
    assert!(
        msg.contains("sourcePathOverride"),
        "the message must name the override as the cause: {msg}"
    );
    assert!(
        msg.contains("remove that `sourcePathOverride`"),
        "and tell the user to remove it: {msg}"
    );
    assert!(
        !msg.contains("set `sourcePathStrategy: PvcNamespacedName` on that source"),
        "the strategy remedy is inert while an override is set: {msg}"
    );

    // A collision with NO override still gets the strategy remedy, unchanged.
    let strategy_policy: crate::SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "apps" },
        "spec": {
            "repository": { "name": "r" },
            "groupBy": "None",
            "sources": [{
                "pvcSelector": { "labelSelector": { "matchLabels": { "app": "pg" } } },
                "sourcePathStrategy": "PvcName",
            }],
        },
    }))
    .expect("typed policy");
    let cross_ns = std::collections::BTreeMap::from([(
        0usize,
        vec![
            PvcTargetRef {
                namespace: "a".into(),
                name: "data".into(),
            },
            PvcTargetRef {
                namespace: "b".into(),
                name: "data".into(),
            },
        ],
    )]);
    let msg = expand_sources(&strategy_policy, "pg-1", &cross_ns)
        .expect_err("two same-named PVCs on PvcName collide")
        .to_string();
    assert!(
        msg.contains("set `sourcePathStrategy: PvcNamespacedName` on that source"),
        "a strategy-derived collision keeps the strategy remedy: {msg}"
    );
    assert!(!msg.contains("sourcePathOverride"), "{msg}");
}

#[test]
fn flipping_source_path_strategy_forks_a_selector_source() {
    // A `PvcName` -> `PvcNamespacedName` flip rewrites EVERY matched PVC's kopia
    // path at once (`/pvc/x` -> `/pvc/ns/x`), re-identifying the source and
    // orphaning every manifest it has taken. That is exactly what
    // IdentityWouldFork exists to catch, and the guard did not cover it while
    // the selector was unimplemented (#346).
    let old: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         groupBy: None\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } } } ]\n",
    );
    let new: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         groupBy: None\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } }, \
                      sourcePathStrategy: PvcNamespacedName } ]\n",
    );
    let err = crate::validate::identity::detect_source_path_fork(&old, &new, true, false)
        .expect("a strategy flip must fork");
    let msg = err.to_string();
    assert!(msg.contains("/pvc/<name>"), "{msg}");
    assert!(msg.contains("/pvc/<namespace>/<name>"), "{msg}");

    // No history, or an explicit acknowledgement, still lets it through.
    assert!(crate::validate::identity::detect_source_path_fork(&old, &new, false, false).is_none());
    assert!(crate::validate::identity::detect_source_path_fork(&old, &new, true, true).is_none());
    // And an unchanged strategy is not a fork.
    assert!(crate::validate::identity::detect_source_path_fork(&old, &old, true, false).is_none());
}

#[test]
fn staging_unknown_access_mode_rejected_via_backup_config() {
    // The legacy-decode `Unknown` value is rejected by the SHARED validator, so the
    // webhook (admission) and controller (defensive) both refuse it identically.
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { accessModes: [ReadWriteOnze] }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(msg.contains("ReadWriteOnze"), "{msg}");
}

#[test]
fn restore_pvc_target_rejects_unknown_and_rwop_combo_access_modes() {
    use crate::common::{ObjectRef, PvcAccessMode as M};
    use crate::restore::PvcTemplate;
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    // A legacy stored (or force-applied) bogus mode: rejected per-CR with the
    // value quoted — this is the graceful path for pre-enforcement data.
    spec.target = RestoreTarget::Pvc(PvcTemplate {
        name: "restored".into(),
        storage_class_name: None,
        capacity: Some("10Gi".into()),
        access_modes: vec![M::Unknown("ReadWriteOnze".into())],
    });
    let err = validate_restore(&spec).unwrap_err();
    assert!(err.to_string().contains("ReadWriteOnze"), "{err}");
    assert!(
        err.to_string().contains("restore.target.pvc.accessModes"),
        "{err}"
    );

    // RWOP combined with another mode: the apiserver would reject the PVC.
    spec.target = RestoreTarget::Pvc(PvcTemplate {
        name: "restored".into(),
        storage_class_name: None,
        capacity: Some("10Gi".into()),
        access_modes: vec![M::ReadWriteOncePod, M::ReadWriteOnce],
    });
    let err = validate_restore(&spec).unwrap_err();
    assert!(err.to_string().contains("ReadWriteOncePod"), "{err}");

    // A canonical single mode passes.
    spec.target = RestoreTarget::Pvc(PvcTemplate {
        name: "restored".into(),
        storage_class_name: None,
        capacity: Some("10Gi".into()),
        access_modes: vec![M::ReadOnlyMany],
    });
    assert!(validate_restore(&spec).is_ok());
}

/// M6: each `ownership.ownerAliases` entry gets the kopia identity shape rule
/// (it becomes an identity hostname via `kopia_lease_identity`); `owner`
/// itself is deliberately NOT tightened (stored pre-M6 CRs may carry strings
/// the lease sanitizer already handles — a new rejection would hard-stop a
/// working Maintenance on its next defensive re-validation).
#[test]
fn maintenance_owner_aliases_are_shape_validated_but_owner_is_not_tightened() {
    use crate::maintenance::{MaintenanceSpec, Ownership};

    let spec = |owner: &str, aliases: Vec<String>| MaintenanceSpec {
        repository: repo_ref(RepositoryKind::Repository, None),
        schedule: crate::maintenance::default_maintenance_schedule(),
        ownership: Ownership {
            owner: owner.into(),
            owner_aliases: aliases,
            takeover_policy: Default::default(),
        },
        mover: None,
        failure_policy: None,
        credential_projection: None,
    };

    // Well-formed aliases (lease strings) pass.
    assert!(
        validate_maintenance(&spec(
            "kopiur/east/prod/nas",
            vec!["kopiur/prod/nas".into()]
        ))
        .is_empty()
    );

    // An alias with an identity delimiter is rejected, naming the entry.
    let errs = validate_maintenance(&spec(
        "kopiur/east/prod/nas",
        vec!["kopiur/prod/nas".into(), "bad@alias".into()],
    ));
    assert_eq!(errs.len(), 1, "{errs:?}");
    let msg = errs[0].to_string();
    assert!(msg.contains("ownerAliases[1]"), "{msg}");
    assert!(msg.contains('@'), "{msg}");

    // A legacy hand-authored owner with an '@' is still accepted (no stored-CR
    // regression) — the lease sanitizer collapses it safely at run time.
    assert!(validate_maintenance(&spec("admin@legacy-host", Vec::new())).is_empty());
}

// --- schedule_cr_growth_warning (issue #249) ---

#[test]
fn hourly_or_slower_schedules_get_no_growth_warning() {
    // Hourly, jittered-hourly (H is minute-of-window, not cadence), and daily are
    // all within the "one CR per hour or less" comfort zone → no warning.
    for cron in ["0 * * * *", "H * * * *", "0 2 * * *", "0 0 * * 0"] {
        assert_eq!(
            schedule_cr_growth_warning(cron),
            None,
            "{cron} should not warn"
        );
    }
}

#[test]
fn sub_hourly_schedules_warn_with_the_fires_per_hour_count() {
    let ten = schedule_cr_growth_warning("*/10 * * * *").expect("*/10 warns");
    assert!(ten.contains("6×/hour"), "{ten}");
    assert!(
        ten.contains("https://kopiur.home-operations.com/backups/"),
        "{ten}"
    );
    let five = schedule_cr_growth_warning("*/5 * * * *").expect("*/5 warns");
    assert!(five.contains("12×/hour"), "{five}");
    let twice = schedule_cr_growth_warning("0,30 * * * *").expect("0,30 warns");
    assert!(twice.contains("2×/hour"), "{twice}");
}

#[test]
fn day_constrained_sub_hourly_schedule_still_warns() {
    // The window anchors on the cron's FIRST fire, so a Sunday-only every-10-min
    // schedule is measured during an active hour (a fixed Monday hour would miss it).
    let w = schedule_cr_growth_warning("*/10 * * * 0").expect("sunday */10 warns");
    assert!(w.contains("6×/hour"), "{w}");
}

/// The `merged` snippet in `deploy/examples/18-inherit-security-context.yaml` — inherit +
/// explicit override — must deserialize into the real typed spec AND pass validation. Guards
/// the example the docs page teaches from rotting (and from the field names being wrong:
/// these types do not `deny_unknown_fields`, so a typo'd optional key is silently dropped).
#[test]
fn example_18_merged_policy_is_valid() {
    let file = include_str!("../../../../deploy/examples/18-inherit-security-context.yaml");
    // Pick the document by name — the file's last document is a commented-out Restore, so
    // "take the last chunk" would silently test nothing.
    let doc = file
        .split("\n---\n")
        .find(|d| d.contains("name: app-data-merged"))
        .expect("the `merged` policy document must exist in example 18");
    // YAML -> serde_json::Value -> typed, the way the cluster does it (CLAUDE.md §5):
    let policy: crate::snapshot_policy::SnapshotPolicy = crate::testutil::from_yaml(doc);

    let mover = policy.spec.mover.as_ref().expect("mover set");
    assert!(
        mover.inherit_security_context_from.is_some(),
        "inheritSecurityContextFrom must survive deserialization (not a dropped unknown key)"
    );
    assert_eq!(
        mover.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000),
        "the explicit override must survive deserialization"
    );
    assert_eq!(
        mover
            .pod_security_context
            .as_ref()
            .and_then(|p| p.supplemental_groups.clone()),
        Some(vec![3001]),
    );
    // And the pair the docs teach must actually be accepted.
    validate_mover(mover, "SnapshotPolicy mover").expect("inherit + explicit must be accepted");
}

/// `RepositoryReplication.spec.mover.inheritSecurityContextFrom` used to be accepted at
/// admission and then silently dropped at reconcile: `repository_replication.rs` passes the
/// explicit contexts straight to `resolve_mover` and never resolves inheritance. The manifest
/// said the mover ran as the workload; it ran as something else, and nothing said otherwise.
///
/// A replication mover copies blobs repo→repo and never reads a workload's files, so there is
/// no workload identity to take. Reject it rather than ignore it.
#[test]
fn replication_mover_rejects_inherit_instead_of_silently_dropping_it() {
    use crate::common::{InheritSecurityContextFrom, MoverSpec, PodSelector, PvcConsumerInherit};
    use k8s_openapi::api::core::v1::SecurityContext;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;

    let with_inherit = |i: InheritSecurityContextFrom| MoverSpec {
        inherit_security_context_from: Some(i),
        ..Default::default()
    };

    // Both variants are equally unhonorable here.
    for inherit in [
        InheritSecurityContextFrom::PvcConsumer(PvcConsumerInherit::default()),
        InheritSecurityContextFrom::WorkloadSelector(PodSelector {
            pod_selector: LabelSelector::default(),
            container: None,
        }),
    ] {
        let err = super::forbid_inherit(
            &with_inherit(inherit),
            "RepositoryReplication spec",
            "is not honored by a replication mover",
        )
        .expect_err("inherit on a replication mover must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("inheritSecurityContextFrom"),
            "the message must name the offending field, got: {msg}"
        );
    }

    // An explicit context — the actual remedy — is still fine.
    let explicit = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(3001),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(super::forbid_inherit(&explicit, "RepositoryReplication spec", "x").is_ok());
    assert!(validate_mover(&explicit, "RepositoryReplication mover").is_ok());
}

/// The same rejection, through the REAL entry point users hit. `validate_repository_replication`
/// is called by both the webhook (`handlers.rs`) and the controller
/// (`repository_replication.rs`), so this covers webhook-disabled installs too.
#[test]
fn replication_validator_surfaces_the_inherit_rejection() {
    use crate::backend::{Backend, S3Backend};
    use crate::common::{InheritSecurityContextFrom, MoverSpec, PvcConsumerInherit};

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
    // Sanity: this spec is otherwise valid, so any error below is the one under test.
    assert!(validate_repository_replication(&spec).is_empty());

    spec.mover = Some(MoverSpec {
        inherit_security_context_from: Some(InheritSecurityContextFrom::PvcConsumer(
            PvcConsumerInherit::default(),
        )),
        ..Default::default()
    });
    let errs = validate_repository_replication(&spec);
    let named = errs.iter().any(|e| {
        matches!(e, ValidationError::InvalidFieldValue { field, .. }
            if field == "RepositoryReplication spec.mover.inheritSecurityContextFrom")
    });
    assert!(
        named,
        "expected the inherit field to be rejected, got: {errs:?}"
    );
    // The message must say WHY and WHAT TO DO, not just "invalid".
    let msg = errs
        .iter()
        .find(|e| {
            matches!(e, ValidationError::InvalidFieldValue { field, .. }
            if field.ends_with("inheritSecurityContextFrom"))
        })
        .map(|e| e.to_string())
        .unwrap();
    assert!(
        msg.contains("there is no workload") && msg.contains("mover.securityContext"),
        "the message must explain the why and name the remedy, got: {msg}"
    );
}

/// The e2e `replication_with_inherit` fixture (crates/e2e/tests/webhook.rs) must be rejected
/// for EXACTLY ONE reason: the inherit field. A fixture that is invalid some other way would
/// still be DENIED at admission, and the e2e test would pass while proving nothing.
#[test]
fn e2e_replication_inherit_fixture_is_rejected_only_for_inherit() {
    let v: serde_json::Value = crate::testutil::from_yaml(
        r#"
sourceRef: { kind: Repository, name: any }
destination: { s3: { bucket: mirror, region: us-east-1 } }
schedule: { cron: "0 5 * * *" }
mover:
  inheritSecurityContextFrom:
    pvcConsumer: {}
"#,
    );
    let spec: crate::repository_replication::RepositoryReplicationSpec =
        serde_json::from_value(v).expect("the e2e fixture shape deserializes");
    let errs = validate_repository_replication(&spec);
    assert_eq!(
        errs.len(),
        1,
        "the fixture must be otherwise valid so the e2e denial is attributable, got: {errs:?}"
    );
    assert!(matches!(
        &errs[0],
        ValidationError::InvalidFieldValue { field, .. }
            if field == "RepositoryReplication spec.mover.inheritSecurityContextFrom"
    ));
}

/// The `mover` shapes the new e2e scenarios build (crates/e2e/tests/security_context_compat.rs)
/// must deserialize into the typed spec. The e2e harness's `cr()` helper panics at *runtime* on
/// a bad shape, so a typo there fails inside a kind cluster minutes later, if at all — and a
/// silently-dropped optional key (no `deny_unknown_fields`) would not fail at all. Pin them here.
#[test]
fn e2e_inherit_scenario_mover_shapes_deserialize() {
    use crate::common::{InheritSecurityContextFrom, MoverSpec};

    // Scenario (c)/(d)/(e): pvcConsumer, alone and with an explicit override.
    let cases: &[(&str, &str)] = &[
        (
            "pvcConsumer alone",
            r#"{ "inheritSecurityContextFrom": { "pvcConsumer": {} } }"#,
        ),
        (
            "pvcConsumer + explicit override",
            r#"{ "inheritSecurityContextFrom": { "pvcConsumer": {} },
                 "securityContext": { "runAsUser": 1000 } }"#,
        ),
    ];
    for (what, json) in cases {
        let mover: MoverSpec = serde_json::from_str(json).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(
            matches!(
                mover.inherit_security_context_from,
                Some(InheritSecurityContextFrom::PvcConsumer(_))
            ),
            "{what}: pvcConsumer must survive deserialization, not be dropped as unknown"
        );
        validate_mover(&mover, "SnapshotPolicy mover")
            .unwrap_or_else(|e| panic!("{what}: must be accepted, got {e}"));
    }

    // The override case must actually carry the explicit UID (the thing the e2e asserts wins).
    let mover: MoverSpec = serde_json::from_str(cases[1].1).unwrap();
    assert_eq!(
        mover.security_context.and_then(|s| s.run_as_user),
        Some(1000)
    );

    // Scenario (c)'s UID-less workload container context.
    let sc: k8s_openapi::api::core::v1::SecurityContext =
        serde_json::from_str(r#"{ "allowPrivilegeEscalation": false }"#).unwrap();
    assert_eq!(
        crate::common::effective_run_as_user(Some(&sc), None),
        None,
        "the e2e's UID-less workload must genuinely pin no UID, or scenario (c) proves nothing"
    );
}

// --- #254: source readOnly ------------------------------------------------

/// Parse a SnapshotPolicy spec the way the apiserver would (YAML → Value → typed),
/// per the repo's testutil rule — never YAML straight into a typed value.
fn policy_yaml(body: &str) -> SnapshotPolicySpec {
    crate::testutil::from_yaml(body)
}

#[test]
fn source_read_only_defaults_to_true_and_accepts_an_explicit_false() {
    use crate::snapshot_policy::source_read_only;
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: data } } ]\n",
    );
    assert!(
        source_read_only(&spec.sources[0]),
        "an unset readOnly must resolve to the CRD's advertised default (true)"
    );
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Snapshot\n\
         sources: [ { pvc: { name: data }, readOnly: false } ]\n",
    );
    assert!(!source_read_only(&spec.sources[0]));
    // Staged copyMethods need no acknowledgement: the fsGroup walk lands on the
    // throwaway staged PVC, never on the workload's volume.
    assert!(validate_backup_config(&spec).is_empty());
}

#[test]
fn writable_nfs_source_is_rejected_because_fsgroup_never_applies_to_it() {
    // readOnly: false exists for exactly one reason — making fsGroup apply — and the
    // kubelet does not apply fsGroup to in-tree NFS volumes at all. Allowing it would
    // ship a knob that cannot do the only thing it is for, while making the export
    // writable to the mover.
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { nfs: { server: nas.lan, path: /export/media }, readOnly: false } ]\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "a writable nfs source must be rejected");
    assert!(msg.contains("fsGroup"), "must say WHY: {msg}");
    // ...and point at what does work on NFS.
    assert!(
        msg.contains("supplementalGroups") || msg.contains("runAsUser"),
        "{msg}"
    );
    // A read-only nfs source stays valid — this rule must not break existing configs.
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { nfs: { server: nas.lan, path: /export/media } } ]\n",
    );
    assert!(validate_backup_config(&spec).is_empty());
}

#[test]
fn direct_plus_writable_source_needs_an_acknowledgement() {
    // The hazard: Direct mounts the LIVE volume, so the kubelet's recursive fsGroup
    // chgrp rewrites production data — and the mover ships fsGroup 65532 by default,
    // so one bool would silently re-group a running app's files.
    let direct = |ack: &str| {
        policy_yaml(&format!(
            "repository: {{ kind: Repository, name: r }}\n\
             copyMethod: Direct\n\
             sources: [ {{ pvc: {{ name: data }}, readOnly: false{ack} }} ]\n"
        ))
    };
    let errs = validate_backup_config(&direct(""));
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "Direct + readOnly: false must be gated");
    assert!(
        msg.contains("acknowledgeLiveMutation"),
        "must name the way through: {msg}"
    );
    assert!(
        msg.contains("Snapshot/Clone"),
        "must offer the safe alternative: {msg}"
    );

    // Acknowledged → allowed. The user has said the words.
    assert!(validate_backup_config(&direct(", acknowledgeLiveMutation: true")).is_empty());
    // Explicitly declined is not an acknowledgement.
    assert!(!validate_backup_config(&direct(", acknowledgeLiveMutation: false")).is_empty());

    // Direct + read-only (the default) is untouched — this gate must not tax the
    // overwhelmingly common config.
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Direct\nsources: [ { pvc: { name: data } } ]\n",
    );
    assert!(validate_backup_config(&spec).is_empty());
}

#[test]
fn a_writable_nfs_source_is_rejected_once_not_told_to_acknowledge_it() {
    // `Direct` + writable + nfs used to yield TWO errors: the (correct) nfs rejection,
    // and advice to set acknowledgeLiveMutation — which could never make it valid, since
    // the nfs rule rejects regardless. The kubelet does not apply fsGroup to in-tree NFS
    // at all, so "the kubelet will rewrite your live volume" is false there to begin with.
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Direct\n\
         sources: [ { nfs: { server: nas.lan, path: /export/media }, readOnly: false } ]\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = format!("{errs:?}");
    assert_eq!(errs.len(), 1, "one mistake, one error: {errs:#?}");
    assert!(
        msg.contains("fsGroup"),
        "and it must be the nfs rejection: {msg}"
    );
    assert!(
        !msg.contains("acknowledgeLiveMutation"),
        "must not advise an acknowledgement that cannot help: {msg}"
    );
}

#[test]
fn a_stale_acknowledgement_is_ignored_rather_than_rejected() {
    // Deliberate deviation from the reject-don't-silently-ignore precedent: rejecting a
    // no-longer-needed ack would make switching copyMethod between Direct and
    // Snapshot/Clone a two-step edit in BOTH directions. An ack is never harmful to carry.
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Snapshot\n\
         sources: [ { pvc: { name: data }, acknowledgeLiveMutation: true } ]\n",
    );
    assert!(validate_backup_config(&spec).is_empty());
}

#[test]
fn writable_source_conflicts_with_a_read_only_many_staged_pvc() {
    // A ReadOnlyMany staged PVC cannot be mounted read-write: without this the kubelet
    // fails the mount at backup time with an opaque error, long after admission.
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Snapshot\n\
         staging: { accessModes: [ReadOnlyMany] }\n\
         sources: [ { pvc: { name: data }, readOnly: false } ]\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = format!("{errs:?}");
    assert!(
        !errs.is_empty(),
        "ReadOnlyMany + readOnly: false must be rejected"
    );
    assert!(msg.contains("ReadOnlyMany"), "{msg}");

    // ReadOnlyMany + the read-only default is the documented pairing — still valid.
    let spec = policy_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Snapshot\n\
         staging: { accessModes: [ReadOnlyMany] }\n\
         sources: [ { pvc: { name: data } } ]\n",
    );
    assert!(validate_backup_config(&spec).is_empty());
}

// --- #258: spec.parameters.epoch ------------------------------------------

fn repo_yaml(body: &str) -> RepositorySpec {
    crate::testutil::from_yaml(body)
}

const REPO_BASE: &str = "backend: { filesystem: { path: /repo } }\n\
                         encryption: { passwordSecretRef: { name: s, key: KOPIA_PASSWORD } }\n";

#[test]
fn epoch_parameters_are_optional_and_accept_go_durations() {
    // The inert case: no parameters block at all changes nothing.
    assert!(validate_repository(&repo_yaml(REPO_BASE)).is_empty());
    // The reporter's fix.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 6h\n    refreshFrequency: 20m\n    \
         advanceOnCount: 20\n    advanceOnSizeMiB: 10\n    checkpointFrequency: 7\n    \
         deleteParallelism: 4\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn an_unparseable_epoch_duration_is_rejected_at_admission() {
    // These are the first CRD durations that reach a kopia CLI, so the webhook's promise —
    // a value it admits never fails at reconcile time — has teeth here.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: every-6-hours\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty());
    assert!(msg.contains("minDuration"), "{msg}");
    assert!(
        msg.contains("6h") || msg.contains("Go-style"),
        "must show the grammar: {msg}"
    );
}

#[test]
fn an_epoch_duration_beyond_kopias_range_is_rejected() {
    // parse_go_duration accepts a bare seconds count of any size, but kopia stores these
    // as a Go time.Duration — an i64 NANOSECOND count, max ~292 years. Left unbounded,
    // `as_nanos() as i64` in the drift comparator wraps to a NEGATIVE number
    // (999999999999999999s -> -6930898828444486144), which would report drift against
    // every observation and re-apply set-parameters on every bootstrap forever.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: \"999999999999999999\"\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(
        !errs.is_empty(),
        "a duration beyond i64 nanoseconds must be rejected"
    );
    assert!(
        msg.contains("292 years") || msg.contains("too large"),
        "{msg}"
    );

    // The realistic values stay valid — the bound must not tax anyone.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 6h\n    refreshFrequency: 20m\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn non_positive_epoch_counts_are_rejected() {
    for field in [
        "advanceOnCount",
        "advanceOnSizeMiB",
        "checkpointFrequency",
        "deleteParallelism",
    ] {
        let spec = repo_yaml(&format!(
            "{REPO_BASE}parameters:\n  epoch:\n    {field}: 0\n"
        ));
        let errs = validate_repository(&spec);
        assert!(!errs.is_empty(), "{field}: 0 must be rejected");
        assert!(format!("{errs:?}").contains(field));
    }
}

#[test]
fn a_read_only_repository_cannot_declare_epoch_parameters() {
    // `kopia repository set-parameters` rewrites the repository-global format blob and
    // HARD-ERRORS on a read-only connection (`storage is read-only`). Silently ignoring
    // the block would leave the user watching a setting that can never land; reject it,
    // the way an NFS source + volumeSnapshotClassName is rejected.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}mode: ReadOnly\nparameters:\n  epoch:\n    minDuration: 6h\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "ReadOnly + parameters must be rejected");
    assert!(msg.contains("ReadOnly"), "{msg}");
    assert!(msg.contains("mode: ReadWrite"), "must name the fix: {msg}");

    // ReadOnly WITHOUT parameters stays valid — this must not tax a plain consumer repo.
    let spec = repo_yaml(&format!("{REPO_BASE}mode: ReadOnly\n"));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn cluster_repository_gets_the_identical_parameters_rules() {
    // The two kinds have fully duplicated reconcilers, so a rule that lands on only one of
    // them is the classic way half this API surface ships as a silent no-op.
    let base = "backend: { filesystem: { path: /repo } }\n\
                encryption: { passwordSecretRef: { name: s, namespace: kopiur-system, key: KOPIA_PASSWORD } }\n\
                allowedNamespaces: { all: true }\n";
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: nonsense\n"
    ));
    let errs = validate_cluster_repository(&spec);
    assert!(
        format!("{errs:?}").contains("minDuration"),
        "ClusterRepository must validate spec.parameters too: {errs:?}"
    );

    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}mode: ReadOnly\nparameters:\n  epoch:\n    minDuration: 6h\n"
    ));
    assert!(
        !validate_cluster_repository(&spec).is_empty(),
        "a ReadOnly ClusterRepository must reject parameters as well"
    );

    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: 6h\n"
    ));
    assert!(validate_cluster_repository(&spec).is_empty());
}

// --- #458: kopia's own epoch floors ---------------------------------------
//
// Every floor here was verified against the pinned kopia 0.23.1 binary, not read off the
// source: `kopia repository set-parameters --epoch-advance-on-count=5` really does exit
// non-zero with "epoch advance on count too low", and because `set-parameters` MERGES the
// flags into the repository's existing parameters before validating the whole set, that one
// rejection also discards every other flag in the same call. That merge is why these are
// admission errors and not warnings: the reporter on #458 declared advanceOnCount: 5 and
// advanceOnSizeMiB: 2 alongside a legal minDuration, and lost the minDuration too.

#[test]
fn kopia_default_epoch_parameters_pass_admission() {
    // The floors must never tax the values kopia itself ships with (refresh 20m,
    // minDuration 24h, advanceOnCount 20, advanceOnSizeMiB 10, checkpointFrequency 7,
    // deleteParallelism 4) — a floor that rejects kopia's own defaults is a broken floor.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 24h\n    refreshFrequency: 20m\n    \
         advanceOnCount: 20\n    advanceOnSizeMiB: 10\n    checkpointFrequency: 7\n    \
         deleteParallelism: 4\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "{:?}",
        validate_repository(&spec)
    );
}

#[test]
fn epoch_advance_on_count_below_kopias_floor_is_rejected() {
    // The reporter's exact value. kopia: "epoch advance on count too low".
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 5\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "advanceOnCount: 5 must be rejected");
    assert!(msg.contains("advanceOnCount"), "{msg}");
    assert!(msg.contains("10"), "must name the floor: {msg}");
    assert!(
        msg.contains("kopia rejects lower values"),
        "must say kopia enforces it: {msg}"
    );
    assert!(
        msg.contains("every parameter in the same apply"),
        "must say the whole call is refused: {msg}"
    );

    // Exactly at the floor is fine.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 10\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn epoch_advance_on_size_below_one_mib_is_rejected() {
    // 2 MiB — the reporter's other value — is LEGAL; only sub-MiB is not, and since the
    // field's unit is MiB the only sub-floor integers are 0 and negatives. Verified on
    // 0.23.1: `--epoch-advance-on-size-mb=-1` errors "epoch advance on size too low",
    // while `=0` is silently dropped by kopia's CLI as "no changes" — which is worse,
    // because the user sees success and nothing happens.
    for bad in ["0", "-1"] {
        let spec = repo_yaml(&format!(
            "{REPO_BASE}parameters:\n  epoch:\n    advanceOnSizeMiB: {bad}\n"
        ));
        let errs = validate_repository(&spec);
        let msg = format!("{errs:?}");
        assert!(!errs.is_empty(), "advanceOnSizeMiB: {bad} must be rejected");
        assert!(msg.contains("advanceOnSizeMiB"), "{msg}");
        assert!(msg.contains("kopia rejects lower values"), "{msg}");
    }

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnSizeMiB: 2\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "2 MiB is above kopia's 1 MiB floor and must be accepted"
    );
}

#[test]
fn epoch_refresh_frequency_above_the_cleanup_safety_margin_is_rejected() {
    // kopia requires cleanupSafetyMargin >= 3 x refreshFrequency, and kopiur has NO
    // cleanupSafetyMargin field at all — so the margin is always kopia's 4h default and
    // any refresh above 80m is guaranteed to fail. Verified: `--epoch-refresh-frequency=90m`
    // errors "invalid cleanup safety margin, must be at least 3x epoch refresh frequency".
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 90m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "refreshFrequency: 90m must be rejected");
    assert!(msg.contains("refreshFrequency"), "{msg}");
    assert!(msg.contains("80m"), "must name the ceiling: {msg}");
    assert!(
        msg.contains("cleanup safety margin"),
        "must quote kopia: {msg}"
    );

    // 80m is exactly 4h/3 — the boundary is inclusive.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 80m\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn min_duration_must_clear_both_the_absolute_and_the_refresh_derived_floor() {
    // (a) minDuration: 10m DECLARED ALONE fails on the live repository, even though 10m is
    // exactly kopia's absolute floor: the repository's untouched refresh of 20m makes
    // 20m x 3 = 60m > 10m, and kopia answers "epoch refresh period is too long, must be
    // 1/3 of minimal epoch duration or shorter". Verified on 0.23.1. This is the single
    // most confusing failure in the whole block, so the message has to spell out both fixes.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 10m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(
        !errs.is_empty(),
        "minDuration: 10m declared alone always fails on the live repository"
    );
    assert!(msg.contains("minDuration"), "{msg}");
    assert!(msg.contains("60m"), "must name the derived floor: {msg}");
    assert!(
        msg.contains("refreshFrequency"),
        "must offer the other fix — lower the refresh: {msg}"
    );
    assert!(
        msg.contains("3 x refreshFrequency"),
        "must name kopia's rule: {msg}"
    );

    // (b) 60m alone clears 3 x kopia's 20m default.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 60m\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "minDuration: 60m alone is exactly 3 x kopia's 20m refresh default"
    );

    // (c) 10m becomes legal the moment a small enough refresh is declared WITH it —
    // `--epoch-min-duration=10m --epoch-refresh-frequency=3m` genuinely succeeds.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 10m\n    refreshFrequency: 3m\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "a declared refreshFrequency <= minDuration/3 makes 10m legal"
    );

    // (d) …but the ABSOLUTE 10m floor still bites: 5m + 1m satisfies the 3x rule and kopia
    // still refuses with "minimum epoch duration too low: 5m0s".
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 5m\n    refreshFrequency: 1m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "5m is below kopia's absolute 10m floor");
    assert!(msg.contains("kopia's minimum is 10m"), "{msg}");
}

#[test]
fn epoch_checkpoint_frequency_and_delete_parallelism_floors() {
    // checkpointFrequency is kopia's rule ("invalid epoch range compaction period", verified
    // with `--epoch-checkpoint-frequency=-1`); deleteParallelism is KOPIUR's own — kopia's
    // Validate() never looks at it — and the message must say so rather than imply kopia
    // would catch it.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    checkpointFrequency: 0\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "checkpointFrequency: 0 must be rejected");
    assert!(msg.contains("kopia rejects lower values"), "{msg}");

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    deleteParallelism: 0\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "deleteParallelism: 0 must be rejected");
    assert!(msg.contains("no workers"), "must say why: {msg}");

    // 1 is the floor for both.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    checkpointFrequency: 1\n    deleteParallelism: 1\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn a_parsed_zero_refresh_frequency_is_rejected() {
    // The #458 failure mode, surviving on the one epoch field that got a ceiling but no
    // floor. `parse_go_duration` accepts "0s"/"0" as a real zero, and kopia's
    // `setDurationParameter` is `if v == 0 { return }` — so the flag is dropped, `anyChange`
    // stays false, and the command exits 0 with `no changes`. Verified on 0.23.1: the
    // repository keeps its 20m and reports it.
    //
    // Downstream that is worse than a plain no-op: `EpochParametersSpec::from_api` renders
    // "0s", `dur_drift` compares 0 against 1_200_000_000_000 forever, so the flag is
    // re-sent on EVERY bootstrap while `status.parameters.epoch.refreshFrequency`
    // permanently disagrees with spec and the user sees success.
    for zero in ["0s", "0", "0m", "0h"] {
        let spec = repo_yaml(&format!(
            "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: {zero:?}\n"
        ));
        let errs = validate_repository(&spec);
        let msg = format!("{errs:?}");
        assert!(
            !errs.is_empty(),
            "refreshFrequency: {zero:?} must be rejected"
        );
        assert!(msg.contains("refreshFrequency"), "{msg}");
        assert!(
            msg.contains("silently ignores"),
            "must say kopia drops it silently: {msg}"
        );
    }

    // The smallest NON-zero value stays valid — the floor must not tax anyone.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 1s\n"
    ));
    assert!(validate_repository(&spec).is_empty());

    // And the sibling durations are already covered: minDuration: 0s falls to the 10m
    // branch rather than needing a zero rule of its own. Asserted so a future refactor
    // cannot quietly open that hole.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 0s\n"
    ));
    assert!(
        !validate_repository(&spec).is_empty(),
        "minDuration: 0s must still be rejected (by the 10m floor)"
    );
}

#[test]
fn the_derived_bounds_admit_that_they_assume_kopias_defaults() {
    // Both derived bounds can reject a call the LIVE repository would accept, because a pure
    // validator cannot read live state:
    //
    //  * the 80m ceiling assumes the 4h cleanupSafetyMargin default, but kopia's CLI exposes
    //    `--epoch-cleanup-safety-margin` — raise it to 23h out of band and 90m is legal
    //    (verified on 0.23.1);
    //  * the minDuration bound assumes the 20m refresh default, but applying
    //    `{minDuration: 60m, refreshFrequency: 5m}` and then dropping refreshFrequency from
    //    spec leaves the live 5m in place, which makes minDuration: 30m legal.
    //
    // The bounds stay (they are right for every repository kopiur itself configured), so the
    // MESSAGE has to own the assumption and point at where the live values are mirrored.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 90m\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        msg.contains("status.parameters.epoch.cleanupSafetyMargin"),
        "must point at the mirrored live margin: {msg}"
    );
    assert!(
        msg.contains("assumed"),
        "must own the assumption rather than state it as fact: {msg}"
    );

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 30m\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        msg.contains("status.parameters.epoch.refreshFrequency"),
        "must point at the mirrored live refresh: {msg}"
    );
    assert!(msg.contains("default"), "{msg}");
}

#[test]
fn the_suggested_refresh_frequency_never_breaks_its_own_ceiling() {
    // `minDuration / 3` is only the right suggestion while it stays under the 80m ceiling.
    // With minDuration: 300m the naive third is 100m, which the ceiling rejects — advice
    // that fails the very next admission is worse than no advice.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 300m\n    refreshFrequency: 200m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty());
    assert!(
        !msg.contains("100m or less"),
        "must not suggest a refreshFrequency its own ceiling forbids: {msg}"
    );
    assert!(msg.contains("80m or less"), "capped at the ceiling: {msg}");
}

#[test]
fn a_min_duration_below_the_absolute_floor_explains_both_rules() {
    // `minDuration: 5m` alone violates BOTH bounds: the absolute 10m floor and the derived
    // 60m one. Reporting the 60m figure while explaining only the 10m rule mismatches
    // why-against-floor, and the old message withheld the fix that does work — 10m WITH a
    // small refreshFrequency. "Lowering refreshFrequency cannot help" is only true with
    // minDuration held fixed, which is not what the user is being asked to do.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 5m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty());
    assert!(
        msg.contains("kopia's minimum is 10m"),
        "the absolute rule: {msg}"
    );
    assert!(
        msg.contains("3 x refreshFrequency"),
        "…and the derived rule, since the reported floor is the derived one: {msg}"
    );
    assert!(
        msg.contains("10m"),
        "must offer the 10m + small-refresh route that actually works: {msg}"
    );

    // Below 10m WITH a refresh small enough to satisfy the 3x rule, only the absolute rule
    // bites — and then the message must not drag in the derived one.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 5m\n    refreshFrequency: 1m\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(msg.contains("kopia's minimum is 10m"), "{msg}");
    assert!(
        !msg.contains("3 x refreshFrequency"),
        "the 3x rule is satisfied here and must not be blamed: {msg}"
    );
}

#[test]
fn the_zero_is_dropped_note_only_appears_for_a_zero() {
    // The note is ~230 characters about what kopia does with a `0`. On `advanceOnCount: 5`
    // it is simply not true of the value in hand, and it crowds out the part that is.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 5\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        !msg.contains("silently ignore"),
        "a non-zero value must not carry the zero-is-dropped note: {msg}"
    );

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 0\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        msg.contains("silently ignore 0"),
        "a zero must still explain that kopia drops it silently: {msg}"
    );
}

#[test]
fn cluster_repository_rejects_the_same_epoch_floors() {
    // validate_repository_parameters is shared, but the two kinds have fully duplicated
    // reconcilers and this is the classic way half an API surface ships inert.
    let base = "backend: { filesystem: { path: /repo } }\n\
                encryption: { passwordSecretRef: { name: s, namespace: kopiur-system, key: KOPIA_PASSWORD } }\n\
                allowedNamespaces: { all: true }\n";
    // The reporter's exact declaration, on the kind they actually used.
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: 6h\n    advanceOnCount: 5\n    \
         advanceOnSizeMiB: 2\n"
    ));
    let errs = validate_cluster_repository(&spec);
    let msg = format!("{errs:?}");
    assert_eq!(
        errs.len(),
        1,
        "only advanceOnCount is out of range — advanceOnSizeMiB: 2 and minDuration: 6h are \
         both legal: {msg}"
    );
    assert!(msg.contains("advanceOnCount"), "{msg}");

    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: 10m\n"
    ));
    assert!(
        !validate_cluster_repository(&spec).is_empty(),
        "the derived minDuration floor must apply to ClusterRepository too"
    );
}

// --- #332: object-lock blob retention -------------------------------------------------

/// An object-lock-capable base. `REPO_BASE` is `filesystem`, which blob retention rejects.
const S3_REPO_BASE: &str = "backend: { s3: { bucket: b } }\n\
                            encryption: { passwordSecretRef: { name: s, key: KOPIA_PASSWORD } }\n";

#[test]
fn blob_retention_accepts_both_modes_and_disable() {
    // The inert case: no blobRetention at all changes nothing about the repository.
    assert!(validate_repository(&repo_yaml(S3_REPO_BASE)).is_empty());

    for mode in ["governance", "compliance"] {
        let spec = repo_yaml(&format!(
            "{S3_REPO_BASE}parameters:\n  blobRetention:\n    {mode}:\n      period: 720h\n"
        ));
        assert!(
            validate_repository(&spec).is_empty(),
            "{mode}/720h must be accepted"
        );
    }

    // Disabling carries no period at all — the type has nowhere to put one.
    let spec = repo_yaml(&format!(
        "{S3_REPO_BASE}parameters:\n  blobRetention:\n    disabled: true\n"
    ));
    assert!(validate_repository(&spec).is_empty());

    // blobRetention alongside epoch, and blobRetention with NO epoch — the second is the
    // regression guard: validate_repository_parameters used to early-return when `epoch`
    // was absent, which would have made every rule below dead code.
    let spec = repo_yaml(&format!(
        "{S3_REPO_BASE}parameters:\n  epoch:\n    minDuration: 6h\n  \
         blobRetention:\n    governance:\n      period: 720h\n"
    ));
    assert!(validate_repository(&spec).is_empty());
    let spec = repo_yaml(&format!(
        "{S3_REPO_BASE}parameters:\n  blobRetention:\n    governance:\n      period: 1h\n"
    ));
    assert!(
        !validate_repository(&spec).is_empty(),
        "blobRetention must be validated even when spec.parameters.epoch is absent"
    );
}

#[test]
fn a_retention_period_below_kopias_one_day_floor_is_rejected() {
    // kopia's own Validate(): "invalid retention-period, the minimum required is 1-day and
    // there is no maximum limit". Catching it here turns a hard set-parameters failure on
    // every reconcile into one admission error.
    // Quoted, because YAML parses a bare `3600` as an integer and `period` is a string —
    // that shape is rejected by the CRD's own `type: string` before it ever reaches here.
    for period in ["1h", "23h", "60m", "\"3600\""] {
        let spec = repo_yaml(&format!(
            "{S3_REPO_BASE}parameters:\n  blobRetention:\n    governance:\n      period: {period}\n"
        ));
        let errs = validate_repository(&spec);
        assert!(
            !errs.is_empty(),
            "{period} is under 24h and must be rejected"
        );
        assert!(
            format!("{errs:?}").contains("minimum of 1 day"),
            "must name kopia's floor: {errs:?}"
        );
    }
    // Exactly the floor is allowed.
    let spec = repo_yaml(&format!(
        "{S3_REPO_BASE}parameters:\n  blobRetention:\n    governance:\n      period: 24h\n"
    ));
    assert!(validate_repository(&spec).is_empty(), "24h is the boundary");
}

#[test]
fn a_retention_period_in_days_is_rejected_with_the_hours_hint() {
    // kopia's CLI DOES accept `30d` (it extends Go's parser), but kopiur's duration grammar
    // is deliberately narrower — h/m/s only, one grammar across every CRD field. `30d` is
    // therefore the single most likely thing a user copying from kopia's docs will write,
    // so the message has to name the fix rather than just say "invalid".
    let spec = repo_yaml(&format!(
        "{S3_REPO_BASE}parameters:\n  blobRetention:\n    governance:\n      period: 30d\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "30d must be rejected");
    assert!(
        msg.contains("720h"),
        "must name the replacement value: {msg}"
    );

    // And the same i64-nanosecond ceiling the epoch durations carry.
    let spec = repo_yaml(&format!(
        "{S3_REPO_BASE}parameters:\n  blobRetention:\n    governance:\n      \
         period: \"999999999999999999\"\n"
    ));
    let errs = validate_repository(&spec);
    assert!(
        !errs.is_empty(),
        "a period beyond i64 nanoseconds is rejected"
    );
    assert!(format!("{errs:?}").contains("292 years"), "{errs:?}");
}

#[test]
fn blob_retention_is_rejected_on_backends_without_object_lock() {
    // On an unsupported backend `set-parameters` does NOT no-op — it hard-fails with
    // `blob-retention: unsupported put-blob option`, and the bootstrap re-runs it every
    // reconcile. Rejecting at admission is what stops that becoming a permanent Warning loop.
    let supported = [
        ("s3", "backend: { s3: { bucket: b } }\n"),
        (
            "azure",
            "backend: { azure: { container: c, storageAccount: a } }\n",
        ),
        ("gcs", "backend: { gcs: { bucket: b } }\n"),
    ];
    let unsupported = [
        ("filesystem", "backend: { filesystem: { path: /repo } }\n"),
        ("b2", "backend: { b2: { bucket: b } }\n"),
        (
            "sftp",
            "backend: { sftp: { host: h, path: /p, username: u } }\n",
        ),
        ("webdav", "backend: { webDav: { url: 'https://w/dav' } }\n"),
        ("rclone", "backend: { rclone: { remotePath: 'r:/p' } }\n"),
        ("gdrive", "backend: { gdrive: { folderId: fid } }\n"),
    ];
    let enc = "encryption: { passwordSecretRef: { name: s, key: KOPIA_PASSWORD } }\n";
    let params = "parameters:\n  blobRetention:\n    governance:\n      period: 720h\n";

    for (name, backend) in supported {
        let spec = repo_yaml(&format!("{backend}{enc}{params}"));
        assert!(
            validate_repository(&spec).is_empty(),
            "{name} supports object lock and must be accepted"
        );
    }
    for (name, backend) in unsupported {
        let spec = repo_yaml(&format!("{backend}{enc}{params}"));
        let errs = validate_repository(&spec);
        assert!(
            !errs.is_empty(),
            "{name} cannot object-lock and must be rejected"
        );
        assert!(
            format!("{errs:?}").contains("does not support object lock"),
            "the message must say why: {errs:?}"
        );
        // ...but the same backend WITHOUT blobRetention stays perfectly valid.
        let spec = repo_yaml(&format!("{backend}{enc}"));
        assert!(
            validate_repository(&spec).is_empty(),
            "{name} without blobRetention must not be taxed"
        );
    }
}

#[test]
fn a_read_only_repository_cannot_declare_blob_retention() {
    let spec = repo_yaml(&format!(
        "{S3_REPO_BASE}mode: ReadOnly\nparameters:\n  blobRetention:\n    \
         governance:\n      period: 720h\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(
        !errs.is_empty(),
        "ReadOnly + blobRetention must be rejected"
    );
    assert!(msg.contains("mode: ReadWrite"), "must name the fix: {msg}");
}

#[test]
fn cluster_repository_gets_the_identical_blob_retention_rules() {
    // The two kinds have fully duplicated reconcilers; a rule landing on only one of them
    // is how half an API surface ships as a silent no-op.
    let base = "backend: { s3: { bucket: b } }\n\
                encryption: { passwordSecretRef: { name: s, namespace: kopiur-system, key: KOPIA_PASSWORD } }\n\
                allowedNamespaces: { all: true }\n";
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  blobRetention:\n    governance:\n      period: 1h\n"
    ));
    assert!(
        format!("{:?}", validate_cluster_repository(&spec)).contains("minimum of 1 day"),
        "ClusterRepository must enforce the retention floor too"
    );

    let fs_base = "backend: { filesystem: { path: /repo } }\n\
                   encryption: { passwordSecretRef: { name: s, namespace: kopiur-system, key: KOPIA_PASSWORD } }\n\
                   allowedNamespaces: { all: true }\n";
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{fs_base}parameters:\n  blobRetention:\n    governance:\n      period: 720h\n"
    ));
    assert!(
        !validate_cluster_repository(&spec).is_empty(),
        "the backend gate must apply to ClusterRepository as well"
    );

    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  blobRetention:\n    governance:\n      period: 720h\n"
    ));
    assert!(validate_cluster_repository(&spec).is_empty());
}

// --- validate_snapshot_replication (issue #368) ---

/// Helper: a named `RepositoryRef` (the shared `repo_ref` pins the name to "r",
/// which the self-target tests need to vary).
fn srepl_ref(kind: RepositoryKind, name: &str, ns: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.to_string(),
        namespace: ns.map(String::from),
    }
}

/// Helper: a minimal valid `SnapshotReplicationSpec` the matrix mutates.
fn srepl_spec(source: RepositoryRef, dest: RepositoryRef, cron: &str) -> SnapshotReplicationSpec {
    SnapshotReplicationSpec {
        source_ref: source,
        destination_ref: dest,
        schedule: crate::common::CronSpec {
            cron: cron.into(),
            jitter: None,
            timezone: None,
        },
        selection: None,
        migrate: None,
        pruning: None,
        mover: None,
        credential_projection: None,
        suspend: false,
    }
}

#[test]
fn srepl_valid_full_spec_has_no_errors() {
    use crate::common::{MigrateThrottle, Throttle};
    use crate::snapshot_replication::{
        IdentityMatcher, IdentitySelection, MigrateOptions, PolicyCopyMode, Pruning, SelectionSpec,
    };
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "nas-primary", None),
        srepl_ref(RepositoryKind::ClusterRepository, "offsite", None),
        "0 6 * * *",
    );
    spec.schedule.jitter = Some("30m".into());
    spec.schedule.timezone = Some("America/Chicago".into());
    spec.selection = Some(SelectionSpec {
        identities: Some(IdentitySelection {
            include: vec![IdentityMatcher {
                username: Some("pg-*".into()),
                hostname: None,
                source_path: None,
            }],
            exclude: vec![IdentityMatcher {
                username: None,
                hostname: None,
                source_path: Some("/scratch/*".into()),
            }],
        }),
        latest_only: true,
    });
    spec.migrate = Some(MigrateOptions {
        parallel: Some(4),
        policies: PolicyCopyMode::Copy,
        throttle: Some(MigrateThrottle {
            source: Some(Throttle {
                download_bytes_per_second: Some(20 * 1024 * 1024),
                ..Default::default()
            }),
            destination: Some(Throttle {
                upload_bytes_per_second: Some(5 * 1024 * 1024),
                write_ops_per_second: Some(50),
                ..Default::default()
            }),
        }),
    });
    spec.pruning = Some(Pruning::Retention(Retention {
        keep_daily: Some(7),
        ..Default::default()
    }));
    assert_eq!(validate_snapshot_replication(&spec), vec![]);
}

#[test]
fn srepl_rejects_bad_refs_on_both_sides() {
    // A namespace on a ClusterRepository ref is rejected for EACH offending ref
    // independently — the aggregate accumulates rather than stopping at the first.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::ClusterRepository, "a", Some("oops-src")),
        srepl_ref(RepositoryKind::ClusterRepository, "b", Some("oops-dst")),
        "0 6 * * *",
    );
    let errs = validate_snapshot_replication(&spec);
    let forbidden: Vec<_> = errs
        .iter()
        .filter(|e| matches!(e, ValidationError::ClusterRepoNamespaceForbidden { .. }))
        .collect();
    assert_eq!(
        forbidden.len(),
        2,
        "both refs must be flagged, got {errs:?}"
    );
}

#[test]
fn srepl_rejects_literal_self_target() {
    // Same kind + name, both namespaces absent → both resolve to this CR's own
    // namespace → self-target.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "nas-primary", None),
        srepl_ref(RepositoryKind::Repository, "nas-primary", None),
        "0 6 * * *",
    );
    let errs = validate_snapshot_replication(&spec);
    match errs.as_slice() {
        [ValidationError::SnapshotReplicationSelfTarget { kind, name }] => {
            assert_eq!(kind, "Repository");
            assert_eq!(name, "nas-primary");
        }
        other => panic!("expected exactly the self-target error, got {other:?}"),
    }
    // The message is what/why/fix for a rejected kubectl apply.
    let msg = errs[0].to_string();
    assert!(msg.contains("nas-primary"), "{msg}");
    assert!(msg.contains("different repository"), "{msg}");

    // Same for a shared ClusterRepository (namespace is structurally absent).
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::ClusterRepository, "shared", None),
        srepl_ref(RepositoryKind::ClusterRepository, "shared", None),
        "0 6 * * *",
    );
    assert!(
        validate_snapshot_replication(&spec)
            .iter()
            .any(|e| matches!(e, ValidationError::SnapshotReplicationSelfTarget { .. }))
    );
    // Same kind+name with an explicit equal namespace on both sides.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "nas-primary", Some("backups")),
        srepl_ref(RepositoryKind::Repository, "nas-primary", Some("backups")),
        "0 6 * * *",
    );
    assert!(
        validate_snapshot_replication(&spec)
            .iter()
            .any(|e| matches!(e, ValidationError::SnapshotReplicationSelfTarget { .. }))
    );
}

#[test]
fn srepl_self_target_needs_kind_name_and_namespace_to_all_match() {
    // Different kind: a Repository and a ClusterRepository sharing a name are
    // different objects.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "shared", None),
        srepl_ref(RepositoryKind::ClusterRepository, "shared", None),
        "0 6 * * *",
    );
    assert!(validate_snapshot_replication(&spec).is_empty());
    // Different explicit namespaces.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "repo", Some("a")),
        srepl_ref(RepositoryKind::Repository, "repo", Some("b")),
        "0 6 * * *",
    );
    assert!(validate_snapshot_replication(&spec).is_empty());
    // None vs Some is undecidable spec-only (Some(ns) may or may not be this
    // CR's namespace) — the pure validator must NOT guess; the webhook's
    // resolved-backend comparison is the backstop.
    let spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "repo", None),
        srepl_ref(RepositoryKind::Repository, "repo", Some("elsewhere")),
        "0 6 * * *",
    );
    assert!(validate_snapshot_replication(&spec).is_empty());
}

#[test]
fn srepl_rejects_bad_cron_timezone_and_jitter_together() {
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "not a cron",
    );
    spec.schedule.timezone = Some("America/Chicgo".into());
    spec.schedule.jitter = Some("30 parsecs".into());
    let errs = validate_snapshot_replication(&spec);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidCron { .. })),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidTimezone { .. })),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field == "SnapshotReplication spec.schedule.jitter"
        )),
        "{errs:?}"
    );
    assert_eq!(errs.len(), 3, "all three problems in one apply: {errs:?}");
}

#[test]
fn srepl_mover_inherit_is_rejected_with_the_adapted_message() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.mover = Some(mover_with_inherit(InheritSecurityContextFrom::Snapshot(
        SnapshotInherit {},
    )));
    let errs = validate_snapshot_replication(&spec);
    match errs.as_slice() {
        [ValidationError::InvalidFieldValue { field, reason }] => {
            assert_eq!(
                field,
                "SnapshotReplication spec.mover.inheritSecurityContextFrom"
            );
            assert!(reason.contains("snapshot-replication mover"), "{reason}");
            assert!(reason.contains("there is no workload"), "{reason}");
        }
        other => panic!("expected the inherit rejection, got {other:?}"),
    }
}

#[test]
fn srepl_plain_mover_is_accepted() {
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.mover = Some(crate::common::MoverSpec::default());
    assert!(validate_snapshot_replication(&spec).is_empty());
}

#[test]
fn srepl_empty_matcher_is_rejected_in_both_lists_with_indexed_paths() {
    use crate::snapshot_replication::{IdentityMatcher, IdentitySelection, SelectionSpec};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.selection = Some(SelectionSpec {
        identities: Some(IdentitySelection {
            include: vec![
                IdentityMatcher {
                    username: Some("pg-*".into()),
                    hostname: None,
                    source_path: None,
                },
                IdentityMatcher::default(), // empty → rejected, include[1]
            ],
            exclude: vec![IdentityMatcher::default()], // empty → rejected, exclude[0]
        }),
        latest_only: false,
    });
    let errs = validate_snapshot_replication(&spec);
    let fields: Vec<&str> = errs
        .iter()
        .filter_map(|e| match e {
            ValidationError::EmptyIdentityMatcher { field } => Some(field.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            "SnapshotReplication spec.selection.identities.include[1]",
            "SnapshotReplication spec.selection.identities.exclude[0]",
        ],
        "got {errs:?}"
    );
}

#[test]
fn srepl_bad_glob_component_is_rejected_per_component() {
    use crate::snapshot_replication::{IdentityMatcher, IdentitySelection, SelectionSpec};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.selection = Some(SelectionSpec {
        identities: Some(IdentitySelection {
            include: vec![IdentityMatcher {
                username: Some("data[0-9]".into()), // unsupported character class
                hostname: Some("ok-*".into()),
                source_path: Some("".into()), // empty pattern
            }],
            exclude: vec![],
        }),
        latest_only: false,
    });
    let errs = validate_snapshot_replication(&spec);
    let fields: Vec<&str> = errs
        .iter()
        .filter_map(|e| match e {
            ValidationError::InvalidFieldValue { field, .. } => Some(field.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            "SnapshotReplication spec.selection.identities.include[0].username",
            "SnapshotReplication spec.selection.identities.include[0].sourcePath",
        ],
        "each bad component flagged, the good one not: {errs:?}"
    );
}

#[test]
fn srepl_migrate_parallel_zero_is_rejected() {
    use crate::snapshot_replication::MigrateOptions;
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.migrate = Some(MigrateOptions {
        parallel: Some(0),
        ..Default::default()
    });
    let errs = validate_snapshot_replication(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field == "SnapshotReplication spec.migrate.parallel"
        )),
        "{errs:?}"
    );
    // >= 1 passes.
    spec.migrate = Some(MigrateOptions {
        parallel: Some(1),
        ..Default::default()
    });
    assert!(validate_snapshot_replication(&spec).is_empty());
}

#[test]
fn srepl_migrate_throttle_rejects_non_positive_rates_per_side() {
    use crate::common::{MigrateThrottle, Throttle};
    use crate::snapshot_replication::MigrateOptions;
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    // A zero on one side and a negative on the other: BOTH must be reported, and
    // each message must name the side + the knob (a per-side cap is useless
    // guidance if the operator can't tell which connection is wrong).
    spec.migrate = Some(MigrateOptions {
        throttle: Some(MigrateThrottle {
            source: Some(Throttle {
                download_bytes_per_second: Some(0),
                ..Default::default()
            }),
            destination: Some(Throttle {
                upload_bytes_per_second: Some(-1),
                write_ops_per_second: Some(0),
                ..Default::default()
            }),
        }),
        ..Default::default()
    });
    let fields: Vec<String> = validate_snapshot_replication(&spec)
        .iter()
        .filter_map(|e| match e {
            ValidationError::InvalidFieldValue { field, .. } => Some(field.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            "SnapshotReplication spec.migrate.throttle.source.downloadBytesPerSecond",
            "SnapshotReplication spec.migrate.throttle.destination.uploadBytesPerSecond",
            "SnapshotReplication spec.migrate.throttle.destination.writeOpsPerSecond",
        ],
        "every offending knob is named, source side first"
    );

    // 1 is the smallest accepted rate; unset knobs are always fine.
    spec.migrate = Some(MigrateOptions {
        throttle: Some(MigrateThrottle {
            source: Some(Throttle {
                download_bytes_per_second: Some(1),
                ..Default::default()
            }),
            destination: Some(Throttle {
                upload_bytes_per_second: Some(1),
                read_ops_per_second: Some(1),
                write_ops_per_second: Some(1),
                ..Default::default()
            }),
        }),
        ..Default::default()
    });
    assert!(validate_snapshot_replication(&spec).is_empty());

    // An empty MigrateThrottle constrains nothing and is accepted (both sides
    // simply inherit their repository's moverDefaults).
    spec.migrate = Some(MigrateOptions {
        throttle: Some(MigrateThrottle::default()),
        ..Default::default()
    });
    assert!(validate_snapshot_replication(&spec).is_empty());
}

#[test]
fn srepl_migrate_throttle_roundtrips_camel_case_through_the_apiserver_path() {
    // YAML → JSON → typed, the way the cluster parses it.
    use crate::snapshot_replication::SnapshotReplicationSpec;
    use crate::testutil::from_yaml;
    let spec: SnapshotReplicationSpec = from_yaml(
        r#"
sourceRef: { name: nas-primary }
destinationRef: { name: offsite }
schedule: { cron: "0 6 * * *" }
migrate:
  parallel: 2
  throttle:
    source:
      downloadBytesPerSecond: 20971520
      readOpsPerSecond: 200
    destination:
      uploadBytesPerSecond: 5242880
      writeOpsPerSecond: 50
"#,
    );
    let t = spec
        .migrate
        .as_ref()
        .and_then(|m| m.throttle.as_ref())
        .expect("migrate.throttle set");
    let src = t.source.as_ref().expect("source side set");
    assert_eq!(src.download_bytes_per_second, Some(20 * 1024 * 1024));
    assert_eq!(src.read_ops_per_second, Some(200));
    assert_eq!(src.upload_bytes_per_second, None);
    let dst = t.destination.as_ref().expect("destination side set");
    assert_eq!(dst.upload_bytes_per_second, Some(5 * 1024 * 1024));
    assert_eq!(dst.write_ops_per_second, Some(50));

    // Re-serializing keeps the camelCase wire shape and elides unset knobs.
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(
        json["migrate"]["throttle"]["source"]["readOpsPerSecond"],
        200
    );
    assert!(
        json["migrate"]["throttle"]["source"]
            .get("uploadBytesPerSecond")
            .is_none(),
        "unset knobs are elided: {json}"
    );
    let reparsed: SnapshotReplicationSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn srepl_retention_that_keeps_nothing_is_rejected() {
    use crate::snapshot_replication::{MirrorSourcePruning, NoPruning, Pruning};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.pruning = Some(Pruning::Retention(Retention::default()));
    let errs = validate_snapshot_replication(&spec);
    assert_eq!(
        errs,
        vec![ValidationError::RetentionKeepsNothing],
        "an all-absent retention keeps nothing"
    );

    // Any keep* bucket satisfies it.
    spec.pruning = Some(Pruning::Retention(Retention {
        keep_annual: Some(1),
        ..Default::default()
    }));
    assert!(validate_snapshot_replication(&spec).is_empty());

    // The marker modes carry no retention and are always fine.
    spec.pruning = Some(Pruning::None(NoPruning {}));
    assert!(validate_snapshot_replication(&spec).is_empty());
    spec.pruning = Some(Pruning::MirrorSource(MirrorSourcePruning {}));
    assert!(validate_snapshot_replication(&spec).is_empty());
}

/// The same rejections, through the REAL wire shape users apply: YAML → JSON →
/// typed, then the aggregate validator (mirrors the RepositoryReplication
/// entry-point test above).
#[test]
fn srepl_yaml_entry_point_rejects_and_accepts() {
    let bad: SnapshotReplicationSpec = crate::testutil::from_yaml(
        r#"
sourceRef: { name: nas-primary }
destinationRef: { name: nas-primary }
schedule: { cron: "0 6 * * *" }
pruning: { retention: {} }
"#,
    );
    let errs = validate_snapshot_replication(&bad);
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::SnapshotReplicationSelfTarget { .. })),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::RetentionKeepsNothing)),
        "{errs:?}"
    );

    let ok: SnapshotReplicationSpec = crate::testutil::from_yaml(
        r#"
sourceRef: { name: nas-primary }
destinationRef: { kind: ClusterRepository, name: offsite }
schedule: { cron: "0 6 * * *", jitter: 30m }
selection:
  identities:
    include:
      - username: pg-*
  latestOnly: true
migrate: { parallel: 2, policies: none }
pruning: { mirrorSource: {} }
"#,
    );
    assert!(validate_snapshot_replication(&ok).is_empty());
}

// --- spec.seed (#380) -------------------------------------------------------

/// A namespaced `Repository` on an object-store backend, with `spec.seed`
/// spliced in from the YAML fragment. Built through the cluster's own path
/// (YAML → JSON value → typed) so the externally-tagged `seed.from` union is
/// exercised exactly as admission sees it.
fn repo_with_seed(seed_yaml: &str) -> RepositorySpec {
    crate::testutil::from_yaml(&format!(
        r#"
backend:
  s3:
    bucket: live
    endpoint: s3.local
    auth: {{ secretRef: {{ name: live-creds }} }}
encryption:
  passwordSecretRef: {{ name: live-creds }}
seed:
{seed_yaml}
"#
    ))
}

/// The `ClusterRepository` counterpart of [`repo_with_seed`].
fn cluster_repo_with_seed(seed_yaml: &str) -> ClusterRepositorySpec {
    crate::testutil::from_yaml(&format!(
        r#"
backend:
  s3:
    bucket: live
    endpoint: s3.local
    auth: {{ secretRef: {{ name: live-creds, namespace: kopiur-system }} }}
encryption:
  passwordSecretRef: {{ name: live-creds, namespace: kopiur-system }}
allowedNamespaces: {{ all: true }}
seed:
{seed_yaml}
"#
    ))
}

const BLOB_SEED: &str = r#"  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { secretRef: { name: mirror-creds } }
"#;

const MIGRATE_SEED: &str = r#"  from:
    repository: { kind: ClusterRepository, name: offsite }
"#;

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
        .find(|e| matches!(e, ValidationError::SeedRequiresMountableRepository { .. }))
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
                ValidationError::SeedSourceRequiresMountableBackend { .. }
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
        .find(|e| matches!(e, ValidationError::SeedOnReadOnlyRepository))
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
        .find(|e| matches!(e, ValidationError::SeedCreateOptionsInert { .. }))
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
            matches!(e, ValidationError::SeedTuningNotApplicable { field, .. } if field == "sync")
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
                ValidationError::SeedTuningNotApplicable { field: f, .. } if f == field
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
        .find(|e| matches!(e, ValidationError::SeedSourceSameAsRepository { .. }))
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
        .find(|e| matches!(e, ValidationError::SeedMountPathCollision { .. }))
        .unwrap_or_else(|| panic!("{errs:?}"));
    let msg = e.to_string();
    assert!(msg.contains("\"/repo\""), "{msg}");
    assert!(msg.contains("not where the data lives"), "{msg}");
}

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
                ValidationError::SeedSourceSecretNamespaceForbidden { .. }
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
        !errs
            .iter()
            .any(|e| matches!(e, ValidationError::SeedSourceSecretNamespaceMismatch { .. })),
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
        ValidationError::SeedSourceSecretNamespaceMismatch {
            secret: "mirror-creds".to_string(),
            namespace: "elsewhere".to_string(),
            repository_namespace: "backups".to_string(),
        }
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
            ValidationError::SeedTuningNotApplicable { field, .. } if field == "migrate"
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
        errs.iter()
            .any(|e| matches!(e, ValidationError::ClusterRepoNamespaceForbidden { .. })),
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

// --- Message-shape lint: the structural guard that keeps the what/why/fix,
// lead-with-specific contract from rotting. `message_shape_issue` flags a
// doubled space, a generic filler lead, a leaked volatile temp fragment, or a
// ramble. Run it over the messages this overhaul reshaped. ---

#[test]
fn every_numeric_bound_message_is_well_formed() {
    // Each NumericBound's rejection (the M3 require_min output) leads with the
    // specific bound and carries a why.
    for bound in [
        NumericBound::Count,
        NumericBound::RatePerSecond,
        NumericBound::Megabytes,
        NumericBound::Seconds,
    ] {
        let e = require_min("Test spec.field", 0, bound).expect("0 is below the minimum");
        assert_eq!(
            crate::message_shape_issue(&e.to_string()),
            None,
            "NumericBound::{bound:?} message not well-formed: {e}"
        );
    }
    let e = require_min("Test spec.backoffLimit", -1, NumericBound::BackoffCount)
        .expect("-1 is below the minimum");
    assert_eq!(crate::message_shape_issue(&e.to_string()), None, "{e}");
}

#[test]
fn representative_validation_error_messages_are_well_formed() {
    // A cross-section of the ValidationError families (short field errors, bespoke
    // long ones, unit variants). Not exhaustive, but broad enough that a sloppy
    // new message in any of these shapes trips the lint.
    let samples = vec![
        ValidationError::MissingRequiredField {
            field: "spec.backend".into(),
        },
        ValidationError::InvalidCron {
            expr: "* *".into(),
            reason: "expected 5 fields".into(),
        },
        ValidationError::DiscoveredMustRetain {
            got: "Delete".into(),
        },
        ValidationError::Immutable {
            field: "spec.backend.s3.bucket".into(),
        },
        ValidationError::MutuallyExclusive {
            a: "pvc".into(),
            b: "pvcSelector".into(),
            context: "snapshot source".into(),
        },
        ValidationError::InsecureServerNotAcknowledged,
        ValidationError::RestoreSourceRepositoryRequired,
        ValidationError::InvalidFieldValue {
            field: "snapshot source nfs.path".into(),
            reason: "must be an absolute export path beginning with '/'".into(),
        },
    ];
    for e in samples {
        assert_eq!(
            crate::message_shape_issue(&e.to_string()),
            None,
            "ValidationError message not well-formed: {e}"
        );
    }
}

// === M1: jitter bounds, startingDeadlineSeconds, pod metadata ===============
//
// The load-bearing property under test in this section is the ADMISSION-ONLY
// ratchet: every one of these tightening rules must reject at the webhook AND be
// invisible to the shared aggregate the reconciler re-runs, so a stored CR that
// violates one keeps reconciling instead of hard-stopping. Each rejection test is
// therefore paired with a regression pin proving the aggregate still accepts it.

fn yaml<T: serde::de::DeserializeOwned>(s: &str) -> T {
    crate::testutil::from_yaml(s)
}

// --- validate_jitter_bounds (the shared primitive) -------------------------

#[test]
fn jitter_bounds_accepts_up_to_24h_and_rejects_beyond() {
    // Exactly the cap is valid — the bound is inclusive.
    for ok in ["1s", "10m", "1h", "23h", "24h", "1440m", "86400s", "86400"] {
        assert!(
            validate_jitter_bounds("spec.schedule.jitter", ok).is_ok(),
            "{ok} must be accepted"
        );
    }
    // One second past it is not, in every spelling of the same duration.
    for bad in ["25h", "86401s", "86401", "1441m"] {
        let err = validate_jitter_bounds("spec.schedule.jitter", bad)
            .expect_err("over-cap jitter must be rejected");
        let ValidationError::InvalidFieldValue { field, reason } = &err else {
            panic!("expected InvalidFieldValue, got {err:?}");
        };
        assert_eq!(field, "spec.schedule.jitter");
        // What / why / fix, all three present.
        assert!(reason.contains("exceeds the 24h maximum"), "{reason}");
        assert!(reason.contains("smaller than the cron period"), "{reason}");
        assert!(reason.contains("offset in the cron expression"), "{reason}");
    }
}

#[test]
fn jitter_bounds_rejects_garbage_with_the_shared_parse_message() {
    // The parse half runs first and reports exactly what `validate_jitter` reports,
    // so a typo reads identically whichever validator caught it.
    // NB "10 m" is deliberately absent: `parse_go_duration` trims inside the unit
    // split, so it parses as 10m. That is pre-existing parser leniency, not
    // something these bounds introduce.
    for bad in ["every-hour", "", "  ", "-5m", "9999999999999999h", "1.5h"] {
        let err = validate_jitter_bounds("spec.schedule.jitter", bad)
            .expect_err("unparseable jitter must be rejected");
        let ValidationError::InvalidFieldValue { reason, .. } = &err else {
            panic!("expected InvalidFieldValue, got {err:?}");
        };
        assert!(
            reason.contains("is not a valid duration"),
            "{bad:?}: {reason}"
        );
    }
}

#[test]
fn max_jitter_is_exactly_24h() {
    // T2-T5 wire this const into schedule resolution; pin the number itself so a
    // "round it up a bit" edit has to change a test that says why.
    assert_eq!(MAX_JITTER, std::time::Duration::from_secs(86_400));
}

// --- SnapshotSchedule: jitter cap + startingDeadlineSeconds ----------------

fn schedule_yaml(extra: &str) -> SnapshotScheduleSpec {
    yaml(&format!(
        "policyRef: {{ name: pg }}\nschedule:\n  cron: \"0 2 * * *\"\n{extra}"
    ))
}

#[test]
fn schedule_over_cap_jitter_is_admission_only() {
    let spec = schedule_yaml("  jitter: 25h\n");
    // Webhook path rejects.
    let errs = validate_backup_schedule_admission_extras(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. } if field == "spec.schedule.jitter"
        )),
        "{errs:?}"
    );
    // Ratchet pin: the shared aggregate the reconciler re-runs still accepts it, so
    // a stored schedule with a 25h jitter keeps firing instead of hard-stopping.
    assert!(
        validate_backup_schedule(&spec).is_empty(),
        "the shared aggregate must NOT gain the bound"
    );

    // Regression: an ordinary jitter passes both paths.
    let ok = schedule_yaml("  jitter: 30m\n");
    assert!(validate_backup_schedule_admission_extras(&ok).is_empty());
    assert!(validate_backup_schedule(&ok).is_empty());
    // And absent jitter is fine everywhere.
    let bare = schedule_yaml("");
    assert!(validate_backup_schedule_admission_extras(&bare).is_empty());
    assert!(validate_backup_schedule(&bare).is_empty());
}

#[test]
fn schedule_negative_starting_deadline_is_admission_only() {
    for bad in [-1i64, -30, i64::MIN] {
        let spec = schedule_yaml(&format!("  startingDeadlineSeconds: {bad}\n"));
        let errs = validate_backup_schedule_admission_extras(&spec);
        let [ValidationError::InvalidFieldValue { field, reason }] = errs.as_slice() else {
            panic!("expected exactly one InvalidFieldValue, got {errs:?}");
        };
        assert_eq!(field, "spec.schedule.startingDeadlineSeconds");
        assert!(reason.contains("must be >= 0"), "{reason}");
        assert!(reason.contains("never runs"), "{reason}");
        // Ratchet pin: a stored schedule with a negative deadline must still
        // reconcile (visibly skipping) rather than stop dead.
        assert!(
            validate_backup_schedule(&spec).is_empty(),
            "the shared aggregate must still accept {bad}"
        );
    }

    // 0 and positive values are legitimate and accepted.
    for ok in [0i64, 1, 300, i64::MAX] {
        let spec = schedule_yaml(&format!("  startingDeadlineSeconds: {ok}\n"));
        assert!(
            validate_backup_schedule_admission_extras(&spec).is_empty(),
            "{ok} must be accepted"
        );
    }
    // Absent is accepted (no deadline).
    assert!(validate_backup_schedule_admission_extras(&schedule_yaml("")).is_empty());
}

#[test]
fn schedule_extras_accumulate_both_problems_in_one_apply() {
    // Both rules are independent, so a spec violating both reports both.
    let spec = schedule_yaml("  jitter: 48h\n  startingDeadlineSeconds: -1\n");
    let errs = validate_backup_schedule_admission_extras(&spec);
    assert_eq!(errs.len(), 2, "{errs:?}");
}

// --- SnapshotPolicy verification jitter -----------------------------------

#[test]
fn verification_over_cap_jitter_is_admission_only() {
    let mk = |j: &str| -> SnapshotPolicySpec {
        yaml(&format!(
            "repository: {{ kind: Repository, name: nas }}\n\
             sources: [{{ pvc: {{ name: data }} }}]\n\
             verification:\n\
             \x20 quick: {{ schedule: {{ cron: \"0 4 * * *\", jitter: {j} }} }}\n\
             \x20 deep: {{ schedule: {{ cron: \"0 5 * * 0\", jitter: {j} }} }}\n"
        ))
    };

    let bad = mk("30h");
    let errs = validate_backup_config_admission_extras(&bad);
    let fields: Vec<&str> = errs
        .iter()
        .filter_map(|e| match e {
            ValidationError::InvalidFieldValue { field, .. } => Some(field.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        [
            "spec.verification.quick.schedule.jitter",
            "spec.verification.deep.schedule.jitter"
        ],
        "both tiers must be checked: {errs:?}"
    );
    // Ratchet pin: the aggregate parses jitter but does NOT bound it.
    assert!(
        validate_backup_config(&bad).is_empty(),
        "the shared aggregate must NOT gain the bound"
    );

    // Regression: valid windows still pass both paths.
    let ok = mk("30m");
    assert!(validate_backup_config_admission_extras(&ok).is_empty());
    assert!(validate_backup_config(&ok).is_empty());

    // A policy with no verification block at all has nothing to check.
    let none: SnapshotPolicySpec = yaml(
        "repository: { kind: Repository, name: nas }\n\
         sources: [{ pvc: { name: data } }]\n",
    );
    assert!(validate_backup_config_admission_extras(&none).is_empty());
}

// --- Maintenance quick/full jitter (never validated before) ---------------

fn maintenance_yaml(quick_j: &str, full_j: &str) -> crate::maintenance::MaintenanceSpec {
    yaml(&format!(
        "repository: {{ kind: Repository, name: nas }}\n\
         ownership: {{ owner: kopiur/nas }}\n\
         schedule:\n\
         \x20 quick: {{ cron: \"0 */6 * * *\", jitter: {quick_j} }}\n\
         \x20 full: {{ cron: \"0 3 * * 0\", jitter: {full_j} }}\n"
    ))
}

#[test]
fn maintenance_jitter_parse_and_bounds_are_admission_only() {
    // Garbage AND over-cap are both new rejections here: `validate_maintenance`
    // checks the crons and timezone only, so stored objects carrying either exist
    // and currently degrade silently to no jitter.
    for (q, f) in [("nonsense", "1h"), ("30m", "48h"), ("bogus", "72h")] {
        let spec = maintenance_yaml(q, f);
        let errs = validate_maintenance_admission_extras(&spec);
        assert!(!errs.is_empty(), "{q}/{f} must be rejected at admission");
        // Ratchet pin: the aggregate the reconciler re-runs still accepts it, so a
        // stored Maintenance keeps running (unspread) rather than hard-stopping.
        assert!(
            validate_maintenance(&spec).is_empty(),
            "the shared aggregate must still accept {q}/{f}: {:?}",
            validate_maintenance(&spec)
        );
    }

    // Both tiers are named individually so a user knows which to fix.
    let errs = validate_maintenance_admission_extras(&maintenance_yaml("bad", "also-bad"));
    let fields: Vec<&str> = errs
        .iter()
        .filter_map(|e| match e {
            ValidationError::InvalidFieldValue { field, .. } => Some(field.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        ["spec.schedule.quick.jitter", "spec.schedule.full.jitter"]
    );

    // Regression: the shipped defaults (30m quick / 1h full) still pass.
    let ok = maintenance_yaml("30m", "1h");
    assert!(validate_maintenance_admission_extras(&ok).is_empty());
    assert!(validate_maintenance(&ok).is_empty());

    // Absent jitter on both tiers is fine.
    let bare: crate::maintenance::MaintenanceSpec = yaml(
        "repository: { kind: Repository, name: nas }\n\
         ownership: { owner: kopiur/nas }\n\
         schedule:\n\
         \x20 quick: { cron: \"0 */6 * * *\" }\n\
         \x20 full: { cron: \"0 3 * * 0\" }\n",
    );
    assert!(validate_maintenance_admission_extras(&bare).is_empty());
}

// --- RepositoryReplication schedule jitter (never validated before) -------

fn repo_replication_yaml(jitter: &str) -> RepositoryReplicationSpec {
    yaml(&format!(
        "sourceRef: {{ kind: Repository, name: nas }}\n\
         destination: {{ filesystem: {{ path: /mirror }} }}\n\
         schedule: {{ cron: \"0 4 * * *\", jitter: {jitter} }}\n"
    ))
}

#[test]
fn repository_replication_jitter_parse_and_bounds_are_admission_only() {
    for bad in ["nonsense", "36h", "9999999999999999h"] {
        let spec = repo_replication_yaml(bad);
        let errs = validate_repository_replication_admission_extras(&spec);
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field, .. } if field == "spec.schedule.jitter"
            )),
            "{bad} must be rejected: {errs:?}"
        );
        // Ratchet pin.
        assert!(
            validate_repository_replication(&spec).is_empty(),
            "the shared aggregate must still accept {bad}: {:?}",
            validate_repository_replication(&spec)
        );
    }

    // Regression: a valid window passes both paths.
    let ok = repo_replication_yaml("1h");
    assert!(validate_repository_replication_admission_extras(&ok).is_empty());
    assert!(validate_repository_replication(&ok).is_empty());
}

// --- SnapshotReplication schedule jitter (parse already shared) -----------

fn snapshot_replication_yaml(jitter: &str) -> SnapshotReplicationSpec {
    yaml(&format!(
        "sourceRef: {{ kind: Repository, name: nas }}\n\
         destinationRef: {{ kind: Repository, name: offsite }}\n\
         schedule: {{ cron: \"0 4 * * *\", jitter: {jitter} }}\n"
    ))
}

#[test]
fn snapshot_replication_over_cap_jitter_is_admission_only() {
    let spec = snapshot_replication_yaml("30h");
    let errs = validate_snapshot_replication_admission_extras(&spec);
    assert!(!errs.is_empty(), "over-cap jitter must be rejected");
    // Ratchet pin: the aggregate parses jitter (and always has) but must not bound it.
    assert!(
        validate_snapshot_replication(&spec).is_empty(),
        "the shared aggregate must NOT gain the bound: {:?}",
        validate_snapshot_replication(&spec)
    );

    // Regression: a valid window passes both; garbage is still caught by the
    // aggregate's pre-existing parse rule (proving we didn't move that check).
    let ok = snapshot_replication_yaml("30m");
    assert!(validate_snapshot_replication_admission_extras(&ok).is_empty());
    assert!(validate_snapshot_replication(&ok).is_empty());
    assert!(!validate_snapshot_replication(&snapshot_replication_yaml("bogus")).is_empty());
}

// --- scheduleDefaults.jitter: a NEW field, so shared is safe --------------

#[test]
fn repository_schedule_defaults_jitter_is_validated_by_the_shared_aggregate() {
    let mk = |j: &str| -> RepositorySpec {
        yaml(&format!(
            "backend: {{ filesystem: {{ path: /repo }} }}\n\
             encryption: {{ passwordSecretRef: {{ name: s }} }}\n\
             scheduleDefaults: {{ jitter: {j} }}\n"
        ))
    };
    // A new field can safely tighten the shared aggregate: no stored Repository can
    // carry a value it rejects, so the reconciler re-running it bricks nothing.
    for bad in ["nonsense", "25h"] {
        let errs = validate_repository(&mk(bad));
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field, .. }
                    if field == "spec.scheduleDefaults.jitter"
            )),
            "{bad} must be rejected: {errs:?}"
        );
    }
    assert!(validate_repository(&mk("10m")).is_empty());
    assert!(validate_repository(&mk("24h")).is_empty());
}

#[test]
fn cluster_repository_schedule_defaults_jitter_is_validated_by_the_shared_aggregate() {
    let mk = |j: &str| -> ClusterRepositorySpec {
        yaml(&format!(
            "backend: {{ filesystem: {{ path: /repo }} }}\n\
             encryption: {{ passwordSecretRef: {{ name: s, namespace: kopia-system }} }}\n\
             allowedNamespaces: {{ all: true }}\n\
             scheduleDefaults: {{ jitter: {j} }}\n"
        ))
    };
    for bad in ["nonsense", "25h"] {
        let errs = validate_cluster_repository(&mk(bad));
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field, .. }
                    if field == "spec.scheduleDefaults.jitter"
            )),
            "{bad} must be rejected: {errs:?}"
        );
    }
    assert!(validate_cluster_repository(&mk("10m")).is_empty());
    assert!(validate_cluster_repository(&mk("24h")).is_empty());
}

// --- validate_pod_metadata -----------------------------------------------

#[test]
fn pod_metadata_rejects_reserved_keys_and_accepts_ordinary_ones() {
    use crate::common::MoverDefaults;

    let md = |labels: &[(&str, &str)], annotations: &[(&str, &str)]| MoverDefaults {
        pod_labels: Some(
            labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        ),
        pod_annotations: Some(
            annotations
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        ),
        ..Default::default()
    };

    // The real-world keys this field exists for all pass.
    let ok = md(
        &[
            ("kueue.x-k8s.io/queue-name", "backups"),
            ("team", "platform"),
            ("app.kubernetes.io/part-of", "kopiur"),
        ],
        &[
            ("sidecar.istio.io/inject", "false"),
            ("linkerd.io/inject", "disabled"),
        ],
    );
    assert!(
        validate_pod_metadata(&ok).is_empty(),
        "{:?}",
        validate_pod_metadata(&ok)
    );

    // kopiur's own domain is reserved on BOTH maps — the operator's value wins the
    // merge, so accepting one would silently drop what the manifest asked for.
    let reserved = md(
        &[(crate::consts::REPO_POOL_LABEL, "Repository-nas")],
        &[(crate::consts::RUN_REQUESTED_ANNOTATION, "now")],
    );
    let errs = validate_pod_metadata(&reserved);
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. } if field.starts_with("moverDefaults.podLabels[")
        )),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field.starts_with("moverDefaults.podAnnotations[")
        )),
        "{errs:?}"
    );

    // The exact `app.kubernetes.io/managed-by` key is reserved, while its siblings
    // under the same prefix are not — the rule is one key, not the whole prefix.
    let managed_by = md(&[("app.kubernetes.io/managed-by", "me")], &[]);
    assert_eq!(validate_pod_metadata(&managed_by).len(), 1);
    let sibling = md(&[("app.kubernetes.io/managed-by-something", "me")], &[]);
    assert!(validate_pod_metadata(&sibling).is_empty());

    // No maps at all → nothing to check.
    assert!(validate_pod_metadata(&MoverDefaults::default()).is_empty());
}

#[test]
fn repository_aggregates_reject_reserved_pod_metadata_keys() {
    // Wired into BOTH repo aggregates (safe: brand-new fields).
    let repo: RepositorySpec = yaml(
        "backend: { filesystem: { path: /repo } }\n\
         encryption: { passwordSecretRef: { name: s } }\n\
         moverDefaults: { podLabels: { \"kopiur.home-operations.com/config\": x } }\n",
    );
    assert!(
        validate_repository(&repo).iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. } if field.starts_with("moverDefaults.podLabels[")
        )),
        "{:?}",
        validate_repository(&repo)
    );

    let cluster: ClusterRepositorySpec = yaml(
        "backend: { filesystem: { path: /repo } }\n\
         encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
         allowedNamespaces: { all: true }\n\
         moverDefaults: { podAnnotations: { \"kopiur.home-operations.com/run-mode\": full } }\n",
    );
    assert!(
        validate_cluster_repository(&cluster)
            .iter()
            .any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field, .. }
                    if field.starts_with("moverDefaults.podAnnotations[")
            )),
        "{:?}",
        validate_cluster_repository(&cluster)
    );
}

#[test]
fn m1_admission_messages_are_well_formed() {
    // The three messages this milestone adds go through the same shape lint as
    // every other operator-facing string: no doubled space, no generic filler
    // lead, no ramble.
    let over_cap = validate_jitter_bounds("spec.schedule.jitter", "25h")
        .expect_err("over-cap jitter must be rejected");
    let negative_deadline = validate_backup_schedule_admission_extras(&schedule_yaml(
        "  startingDeadlineSeconds: -1\n",
    ))
    .pop()
    .expect("a negative deadline must be rejected");
    let reserved = {
        let md = crate::common::MoverDefaults {
            pod_labels: Some(
                [(crate::consts::REPO_POOL_LABEL.to_string(), "x".to_string())]
                    .into_iter()
                    .collect(),
            ),
            ..Default::default()
        };
        validate_pod_metadata(&md)
            .pop()
            .expect("a reserved key must be rejected")
    };
    for e in [over_cap, negative_deadline, reserved] {
        assert_eq!(
            crate::message_shape_issue(&e.to_string()),
            None,
            "M1 message not well-formed: {e}"
        );
    }
}

// --- Snapshot.spec.mover (#464) ---

#[test]
fn snapshot_mover_rejects_requests_exceeding_limits() {
    use crate::snapshot::SnapshotSpec;
    let spec: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 resources:\n\
         \x20   requests: { memory: 4Gi }\n\
         \x20   limits: { memory: 1Gi }\n",
    );
    let errs = validate_backup(&spec, Some(Origin::Manual));
    assert_eq!(errs.len(), 1, "{errs:?}");
    match &errs[0] {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(field, "Snapshot mover resources.requests.memory");
            assert!(reason.contains("exceeds limit"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }
}

#[test]
fn snapshot_mover_rejects_the_restore_only_snapshot_inherit() {
    use crate::snapshot::SnapshotSpec;
    let spec: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 inheritSecurityContextFrom: { snapshot: {} }\n",
    );
    let errs = validate_backup(&spec, Some(Origin::Manual));
    assert_eq!(errs.len(), 1, "{errs:?}");
    match &errs[0] {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(field, "snapshot.mover.inheritSecurityContextFrom.snapshot");
            assert!(reason.contains("restore-only"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }
}

#[test]
fn snapshot_mover_admits_pvc_consumer_and_a_plain_override() {
    use crate::snapshot::SnapshotSpec;
    // `pvcConsumer` is deliberately ADMITTED: `validate_backup` is client-free, so it
    // cannot see whether the referenced policy has a source PVC to derive a consumer
    // from. The controller resolves it and parks the run with a named reason when it
    // cannot — better than an admission refusal built on missing information.
    let consumer: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 inheritSecurityContextFrom: { pvcConsumer: {} }\n",
    );
    assert!(
        validate_backup(&consumer, Some(Origin::Manual)).is_empty(),
        "pvcConsumer must be admitted on a Snapshot"
    );

    let plain: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 resources: { requests: { memory: 2Gi } }\n\
         \x20 securityContext: { runAsUser: 1000 }\n\
         \x20 cache: { capacity: 20Gi }\n\
         \x20 ttlSecondsAfterFinished: 60\n",
    );
    assert!(validate_backup(&plain, Some(Origin::Manual)).is_empty());
    let m = plain.mover.as_ref().expect("mover decoded");
    assert_eq!(
        m.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000)
    );
    assert_eq!(
        m.cache.as_ref().and_then(|c| c.capacity.as_deref()),
        Some("20Gi")
    );
    assert_eq!(m.ttl_seconds_after_finished, Some(60));
}

#[test]
fn effective_backup_mover_layers_snapshot_over_policy() {
    use crate::snapshot::{SnapshotSpec, effective_backup_mover};
    use crate::snapshot_policy::SnapshotPolicySpec;

    let policy: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         mover:\n\
         \x20 securityContext: { runAsUser: 1000 }\n\
         \x20 cache: { capacity: 8Gi, contentCacheSizeMb: 4096 }\n\
         \x20 ttlSecondsAfterFinished: 3600\n",
    );
    let snapshot: SnapshotSpec = crate::testutil::from_yaml(
        "policyRef: { name: pg }\n\
         mover:\n\
         \x20 cache: { contentCacheSizeMb: 16384 }\n\
         \x20 resources: { requests: { memory: 4Gi } }\n",
    );

    let merged = effective_backup_mover(&snapshot, &policy).expect("both layers present");
    // Snapshot-set field wins…
    assert_eq!(
        merged.cache.as_ref().and_then(|c| c.content_cache_size_mb),
        Some(16384)
    );
    // …snapshot-only field lands…
    assert_eq!(
        merged
            .resources
            .as_ref()
            .and_then(|r| r.requests.as_ref())
            .and_then(|r| r.get("memory"))
            .map(|q| q.0.as_str()),
        Some("4Gi")
    );
    // …and everything the snapshot omits falls through to the policy.
    assert_eq!(
        merged.cache.as_ref().and_then(|c| c.capacity.as_deref()),
        Some("8Gi")
    );
    assert_eq!(
        merged.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000)
    );
    assert_eq!(merged.ttl_seconds_after_finished, Some(3600));

    // Either layer alone passes through verbatim; neither yields None (so a
    // pre-feature Snapshot resolves exactly as before).
    let bare: SnapshotSpec = crate::testutil::from_yaml("policyRef: { name: pg }\n");
    assert_eq!(
        effective_backup_mover(&bare, &policy).as_ref(),
        policy.mover.as_ref()
    );
    let mut policy_no_mover = policy.clone();
    policy_no_mover.mover = None;
    assert_eq!(
        effective_backup_mover(&snapshot, &policy_no_mover).as_ref(),
        snapshot.mover.as_ref()
    );
    assert!(effective_backup_mover(&bare, &policy_no_mover).is_none());
}

// --- stream sources -------------------------------------------------------
//
// These go through the YAML→JSON→typed bridge (the API-server path) rather than
// building `Source` literals, because the bug they guard only exists on that path:
// `readOnly` and `sourcePathStrategy` carry SCHEMA DEFAULTS the API server
// materializes onto every source before admission runs, so a hand-built literal
// with `read_only: None` cannot reproduce what the cluster actually sends.

/// The shape the API server delivers: the policy as written, plus the defaults it
/// stamps in. Anything asserting "the user did not set this" must be tested here.
fn stream_source_as_served(extra: &str) -> Source {
    let yaml = format!(
        r#"
stream:
  fileName: postgres.sql
  workloadExec:
    podSelector:
      matchLabels: {{ app: postgres }}
    container: postgres
    command: ["sh", "-ec", "pg_dumpall"]
# --- materialized by the API server from the CRD schema defaults ---
readOnly: true
sourcePathStrategy: PvcName
{extra}
"#
    );
    crate::testutil::from_yaml(&yaml)
}

/// The regression this file exists for: a stream policy written WITHOUT any
/// PVC-only field must still be accepted after the API server has defaulted
/// `readOnly: true` and `sourcePathStrategy: PvcName` onto it.
///
/// This failed against a real cluster — every valid stream policy was rejected with
/// "readOnly does not apply to a stream source" for a field the user never wrote.
#[test]
fn a_stream_source_survives_the_api_servers_materialized_defaults() {
    let source = stream_source_as_served("");
    assert!(
        validate_source(&source).is_ok(),
        "materialized schema defaults must not be mistaken for user intent: {:?}",
        validate_source(&source)
    );
}

/// The value that would actually mean something is still refused.
#[test]
fn read_only_false_is_rejected_on_a_stream_source() {
    let mut source = stream_source_as_served("");
    source.read_only = Some(false);
    let err = validate_source(&source).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("readOnly: false does not apply"), "{msg}");
    assert!(msg.contains("mounts no volume"), "{msg}");
}

/// A non-default path strategy is a real request, and meaningless here.
#[test]
fn a_non_default_source_path_strategy_is_rejected_on_a_stream_source() {
    let mut source = stream_source_as_served("");
    source.source_path_strategy =
        Some(crate::snapshot_policy::SourcePathStrategy::PvcNamespacedName);
    let err = validate_source(&source).unwrap_err();
    assert!(err.to_string().contains("sourcePathStrategy"), "{err}");
}

/// `acknowledgeLiveMutation` has NO schema default, so its presence IS user intent.
#[test]
fn acknowledge_live_mutation_is_rejected_on_a_stream_source() {
    let source = stream_source_as_served("acknowledgeLiveMutation: true");
    let err = validate_source(&source).unwrap_err();
    assert!(err.to_string().contains("acknowledgeLiveMutation"), "{err}");
}

/// A path-shaped `fileName` is a security problem, not a style one: kopia stores it
/// verbatim as the entry name, so a restore would write outside its destination.
#[test]
fn a_path_shaped_file_name_is_rejected() {
    for bad in ["../escape.sql", "sub/dir.sql", "/abs.sql", ".", "..", ""] {
        let mut source = stream_source_as_served("");
        source.stream.as_mut().unwrap().file_name = bad.to_string();
        let err =
            validate_source(&source).expect_err(&format!("`{bad}` must be rejected as a fileName"));
        let msg = err.to_string();
        assert!(
            msg.contains("single file name") || msg.contains("not a usable file name"),
            "`{bad}`: {msg}"
        );
    }
}

/// An empty selector matches every pod in the namespace — never what was meant.
#[test]
fn an_empty_pod_selector_is_rejected() {
    let source: Source = crate::testutil::from_yaml(
        r#"
stream:
  fileName: postgres.sql
  workloadExec:
    podSelector: {}
    command: ["pg_dumpall"]
readOnly: true
"#,
    );
    let err = validate_source(&source).unwrap_err();
    assert!(err.to_string().contains("matches every pod"), "{err}");
}

/// A stream source cannot share a policy with other sources: expansion only fans out
/// selector sources, so the others would be silently skipped.
#[test]
fn a_stream_source_must_be_its_policys_only_source() {
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        r#"
repository: { kind: Repository, name: r }
sources:
  - pvc: { name: data }
  - stream:
      fileName: postgres.sql
      workloadExec:
        podSelector: { matchLabels: { app: postgres } }
        command: ["pg_dumpall"]
"#,
    );
    let errs = validate_backup_config(&spec);
    assert!(
        errs.iter().any(|e| e.to_string().contains("only source")),
        "expected an only-source rejection, got {errs:?}"
    );
}

/// A `stream` source's kopia path IS its identity, so renaming `fileName` forks
/// it exactly as changing a PVC's `sourcePathOverride` forks that PVC (#451).
///
/// This was uncovered: `pvc_source_effective_path` returns `None` for a source
/// with no `pvc`, so a `fileName` rename passed admission silently and the next
/// backup started a fresh history under `/stream/<new>` while the old
/// `/stream/<old>` aged out under retention — the same orphan-every-manifest
/// outcome the guard exists to prevent, with no warning and no ack.
#[test]
fn source_path_fork_catches_a_renamed_stream_file() {
    let mk = |file: &str, path_override: Option<&str>| -> SnapshotPolicySpec {
        let mut s: SnapshotPolicySpec = crate::testutil::from_yaml(&format!(
            r#"
repository: {{ kind: Repository, name: r }}
sources:
  - stream:
      fileName: {file}
      workloadExec:
        podSelector: {{ matchLabels: {{ app: postgres }} }}
        command: ["sh", "-ec", "pg_dumpall"]
    readOnly: true
    sourcePathStrategy: PvcName
"#
        ));
        s.sources[0].source_path_override = path_override.map(String::from);
        s
    };

    // `postgres.sql` → `pg.sql`: /stream/postgres.sql → /stream/pg.sql ⇒ fork.
    let old = mk("postgres.sql", None);
    let new = mk("pg.sql", None);
    let err = detect_source_path_fork(&old, &new, true, false)
        .expect("renaming a stream fileName must trip IdentityWouldFork");
    match &err {
        ValidationError::IdentityWouldFork { old, new } => {
            assert_eq!(old, "/stream/postgres.sql");
            assert_eq!(new, "/stream/pg.sql");
        }
        other => panic!("expected IdentityWouldFork, got {other:?}"),
    }

    // The escape hatches behave exactly as they do for a PVC source.
    assert!(
        detect_source_path_fork(&old, &new, true, true).is_none(),
        "the allow-identity-change ack must release it"
    );
    assert!(
        detect_source_path_fork(&old, &new, false, false).is_none(),
        "no history means nothing to orphan"
    );
    assert!(
        detect_source_path_fork(&old, &mk("postgres.sql", None), true, false).is_none(),
        "an unchanged fileName is not a fork"
    );

    // Adding a `sourcePathOverride` moves the recorded path too, so it forks.
    assert!(
        detect_source_path_fork(&old, &mk("postgres.sql", Some("/dumps/pg")), true, false)
            .is_some(),
        "overriding a stream source's path re-identifies it"
    );
    // ...and removing it forks back.
    assert!(
        detect_source_path_fork(&mk("postgres.sql", Some("/dumps/pg")), &old, true, false)
            .is_some()
    );
}

/// Keyed by POSITION, because a stream source has no PVC name to match across an
/// edit. Two stream sources swapping places therefore fork — correctly: each
/// index's recorded path changed, and index is what
/// `Snapshot.spec.source.sourceIndex` pins.
#[test]
fn stream_source_forks_are_keyed_by_position() {
    let two = |a: &str, b: &str| -> SnapshotPolicySpec {
        crate::testutil::from_yaml(&format!(
            r#"
repository: {{ kind: Repository, name: r }}
sources:
  - stream:
      fileName: {a}
      workloadExec:
        podSelector: {{ matchLabels: {{ app: a }} }}
        command: ["a"]
  - stream:
      fileName: {b}
      workloadExec:
        podSelector: {{ matchLabels: {{ app: b }} }}
        command: ["b"]
"#
        ))
    };
    // Same set, different order ⇒ both indices' paths changed ⇒ fork.
    assert!(
        detect_source_path_fork(&two("a.sql", "b.sql"), &two("b.sql", "a.sql"), true, false)
            .is_some()
    );
    // Identical ⇒ no fork.
    assert!(
        detect_source_path_fork(&two("a.sql", "b.sql"), &two("a.sql", "b.sql"), true, false)
            .is_none()
    );
    // A source APPENDED at a new index has no old baseline, so it never forks —
    // same rule the selector guard uses.
    let one: SnapshotPolicySpec = crate::testutil::from_yaml(
        r#"
repository: { kind: Repository, name: r }
sources:
  - stream:
      fileName: a.sql
      workloadExec:
        podSelector: { matchLabels: { app: a } }
        command: ["a"]
"#,
    );
    assert!(detect_source_path_fork(&one, &two("a.sql", "b.sql"), true, false).is_none());
}

/// A source that CHANGES KIND at a fixed index forks, and neither kind-specific
/// arm could see it: the PVC arm keys on PVC name (absent from the stream side)
/// and the stream arm keys on `fileName` (absent from the PVC side), so
/// `stream → pvc` at index 0 rewrote `/stream/dump.sql` to `/pvc/data` — the
/// orphan-every-manifest outcome the guard exists for — and passed admission
/// silently. The index-keyed backstop catches it in both directions.
#[test]
fn source_path_fork_catches_a_source_that_changes_kind_at_one_index() {
    let stream: SnapshotPolicySpec = crate::testutil::from_yaml(
        r#"
repository: { kind: Repository, name: r }
sources:
  - stream:
      fileName: dump.sql
      workloadExec:
        podSelector: { matchLabels: { app: postgres } }
        command: ["pg_dumpall"]
"#,
    );
    let pvc: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: data } } ]\n",
    );
    let nfs: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { nfs: { server: nas, path: /export/db } } ]\n",
    );

    // stream → pvc, and back.
    let err = detect_source_path_fork(&stream, &pvc, true, false)
        .expect("stream -> pvc at index 0 re-identifies the source");
    match &err {
        ValidationError::IdentityWouldFork { old, new } => {
            assert_eq!(old, "/stream/dump.sql");
            assert_eq!(new, "/pvc/data");
        }
        other => panic!("expected IdentityWouldFork, got {other:?}"),
    }
    assert!(detect_source_path_fork(&pvc, &stream, true, false).is_some());

    // stream → nfs, pvc → nfs, and back: every kind pair at a fixed index.
    for (a, b) in [(&stream, &nfs), (&nfs, &stream), (&pvc, &nfs), (&nfs, &pvc)] {
        assert!(
            detect_source_path_fork(a, b, true, false).is_some(),
            "a kind change at index 0 always re-identifies the source"
        );
    }

    // The escape hatches still apply, and an unchanged spec is never a fork.
    assert!(detect_source_path_fork(&stream, &pvc, true, true).is_none());
    assert!(detect_source_path_fork(&stream, &pvc, false, false).is_none());
    for same in [&stream, &pvc, &nfs] {
        assert!(detect_source_path_fork(same, same, true, false).is_none());
    }
}

/// REORDERING two plain `pvc:` sources trips the backstop, deliberately. Index is
/// what `Snapshot.spec.source.sourceIndex` pins, and for a selector-free policy
/// only `sources[0]` is ever backed up — so the swap genuinely changes which
/// volume the policy captures. It needs the `allow-identity-change` ack, which is
/// exactly the confirmation such an edit deserves.
#[test]
fn reordering_plain_pvc_sources_needs_the_ack() {
    let order = |a: &str, b: &str| -> SnapshotPolicySpec {
        crate::testutil::from_yaml(&format!(
            "repository: {{ kind: Repository, name: r }}\n\
             sources: [ {{ pvc: {{ name: {a} }} }}, {{ pvc: {{ name: {b} }} }} ]\n"
        ))
    };
    let err = detect_source_path_fork(&order("a", "b"), &order("b", "a"), true, false)
        .expect("swapping sources[0] changes what the policy backs up");
    match &err {
        ValidationError::IdentityWouldFork { old, new } => {
            assert_eq!(old, "/pvc/a");
            assert_eq!(new, "/pvc/b");
        }
        other => panic!("expected IdentityWouldFork, got {other:?}"),
    }
    assert!(detect_source_path_fork(&order("a", "b"), &order("b", "a"), true, true).is_none());
    assert!(detect_source_path_fork(&order("a", "b"), &order("a", "b"), true, false).is_none());
}

/// #477: a delete-Job cap of 0 would never delete anything, and there is no
/// "unlimited" spelling (unlimited is the herd #477 describes). Omit the
/// field for the default of 1.
#[test]
fn repository_concurrency_rejects_a_zero_delete_job_cap() {
    use crate::common::ConcurrencySpec;
    let zero = ConcurrencySpec {
        max_concurrent_delete_jobs: Some(0),
        ..Default::default()
    };
    let errs = validate_repository_concurrency(Some(&zero), "ClusterRepository");
    assert_eq!(errs.len(), 1, "{errs:?}");
    let msg = errs[0].to_string();
    assert!(
        msg.contains("ClusterRepository spec.concurrency.maxConcurrentDeleteJobs"),
        "{msg}"
    );
    assert!(msg.contains("at least 1"), "{msg}");

    let two = ConcurrencySpec {
        max_concurrent_delete_jobs: Some(2),
        ..Default::default()
    };
    assert!(validate_repository_concurrency(Some(&two), "Repository").is_empty());
    assert!(validate_repository_concurrency(None, "Repository").is_empty());
    // maxConcurrentJobs keeps its own meaning: 0 is "unlimited", not an error.
    let pool_zero = ConcurrencySpec {
        max_concurrent_jobs: Some(0),
        ..Default::default()
    };
    assert!(validate_repository_concurrency(Some(&pool_zero), "Repository").is_empty());
}

// --- #547: Job-name length warnings (WorkloadWithJob `<job>-pgt-0`) -----------

#[test]
fn job_name_length_warning_only_past_the_job_name_budget() {
    use crate::consts::JOB_NAME_MAX;
    assert_eq!(job_name_length_warning("Snapshot", "db-1"), None);
    assert_eq!(
        job_name_length_warning("Restore", &"r".repeat(JOB_NAME_MAX)),
        None
    );
    let long = "r".repeat(JOB_NAME_MAX + 1);
    let w = job_name_length_warning("Restore", &long).expect("58 chars warns");
    assert!(w.contains(&long), "{w}");
    assert!(w.contains("58 characters"), "{w}");
    assert!(w.contains("Fix:"), "{w}");
    assert!(w.contains("57"), "{w}");
}

#[test]
fn scheduled_job_name_length_warning_accounts_for_the_slot_stamp() {
    // `<schedule>-<14 digits>` is 15 longer than the schedule name.
    assert_eq!(scheduled_job_name_length_warning(&"s".repeat(42)), None);
    let w = scheduled_job_name_length_warning(&"s".repeat(43)).expect("43 + 15 = 58 warns");
    assert!(w.contains("58-character"), "{w}");
    assert!(w.contains("Fix:"), "{w}");
}

// --- validate_restore: partial restore selection (#689) ---

fn restore_selecting(paths: &[&str]) -> RestoreSpec {
    use crate::common::ObjectRef;
    use crate::restore::PathSelection;
    RestoreSpec {
        selection: Some(PathSelection {
            paths: paths.iter().map(|p| p.to_string()).collect(),
        }),
        ..restore_with(
            RestoreSource::SnapshotRef(ObjectRef {
                name: "snap".into(),
                namespace: None,
            }),
            None,
        )
    }
}

#[test]
fn restore_selection_accepts_normalized_relative_paths() {
    for paths in [
        &["docs/report.odt"][..],
        &["music/album", "docs/report.odt"],
        &["a b/c d.txt"],
        &[".hidden/file"],
        &["docs/report.odt", "docs/report.odt.bak"],
        &["dir..name/x"],
    ] {
        let spec = restore_selecting(paths);
        assert_eq!(validate_restore(&spec), Ok(()), "paths {paths:?}");
    }
}

#[test]
fn restore_selection_rejects_unsafe_or_unnormalized_paths() {
    // Each case is (path, a substring the actionable reason must contain).
    let cases = [
        ("", "is empty"),
        ("/etc/passwd", "is absolute"),
        ("../etc/passwd", "'..'"),
        ("docs/../../etc", "'..'"),
        ("docs/..", "'..'"),
        ("./docs", "'.' segment"),
        ("docs/./x", "'.' segment"),
        ("docs//x", "empty segment"),
        ("docs/", "trailing slash"),
        ("..", "'..'"),
        ("docs/\nx", "control character"),
    ];
    for (path, needle) in cases {
        let err = validate_restore(&restore_selecting(&[path])).unwrap_err();
        let msg = err.to_string();
        assert!(
            matches!(
                err,
                ValidationError::RestoreSelectionPathInvalid { index: 0, .. }
            ),
            "path {path:?} -> {err:?}"
        );
        assert!(msg.contains(needle), "path {path:?}: {msg}");
        assert!(msg.contains("spec.selection.paths[0]"), "{msg}");
    }
    let long_name = "x".repeat(256);
    assert!(validate_restore(&restore_selecting(&[&long_name])).is_err());
    let too_long = "a/".repeat(2049) + "z";
    assert!(validate_restore(&restore_selecting(&[&too_long])).is_err());
}

#[test]
fn restore_selection_rejects_duplicates_and_nested_paths() {
    let err = validate_restore(&restore_selecting(&["music", "docs", "music"])).unwrap_err();
    assert!(
        matches!(
            err,
            ValidationError::RestoreSelectionPathInvalid { index: 2, .. }
        ),
        "{err:?}"
    );
    assert!(
        err.to_string()
            .contains("duplicates spec.selection.paths[0]")
    );

    let err = validate_restore(&restore_selecting(&["docs/report.odt", "docs"])).unwrap_err();
    assert!(
        matches!(
            err,
            ValidationError::RestoreSelectionPathInvalid { index: 0, .. }
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("already restores it"), "{err}");
}

#[test]
fn restore_selection_rejects_empty_and_oversized_lists() {
    assert!(matches!(
        validate_restore(&restore_selecting(&[])),
        Err(ValidationError::MissingRequiredField { .. })
    ));
    let many: Vec<String> = (0..=MAX_SELECTION_PATHS).map(|i| format!("f{i}")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    let err = validate_restore(&restore_selecting(&refs)).unwrap_err();
    assert!(
        err.to_string().contains("more than the 64 allowed"),
        "{err}"
    );

    // 64 distinct paths each under the per-path cap still must not exceed the
    // total the work spec can carry, or the Restore is admitted but never starts.
    let long: Vec<String> = (0..MAX_SELECTION_PATHS)
        .map(|i| format!("{i:02}/{}/{}", "x".repeat(250), "y".repeat(250)))
        .collect();
    let refs: Vec<&str> = long.iter().map(String::as_str).collect();
    assert!(long.iter().map(String::len).sum::<usize>() > MAX_SELECTION_TOTAL_BYTES);
    let err = validate_restore(&restore_selecting(&refs)).unwrap_err();
    assert!(err.to_string().contains("a restore Job can carry"), "{err}");
}

#[test]
fn restore_selection_with_file_deletion_is_admitted_because_deletion_is_scoped() {
    // kopia's --delete-extra on a sub-path restore only prunes INSIDE
    // `<target>/<path>` (proven against real kopia in
    // crates/kopia/tests/integration_roundtrip.rs), so the combination is
    // well-defined: it mirrors each selected directory, never anything outside.
    use crate::restore::RestoreOptions;
    let spec = RestoreSpec {
        options: Some(RestoreOptions {
            enable_file_deletion: true,
            ..Default::default()
        }),
        ..restore_selecting(&["music/album"])
    };
    assert_eq!(validate_restore(&spec), Ok(()));
}

#[test]
fn restore_selection_is_rejected_with_a_stream_exec_target() {
    use crate::restore::StreamExecTarget;
    let spec = RestoreSpec {
        target: RestoreTarget::StreamExec(StreamExecTarget {
            file_name: "postgres.sql".into(),
            workload_exec: crate::snapshot_policy::StreamExec {
                pod_selector: LabelSelector {
                    match_labels: Some(BTreeMap::from([("app".to_string(), "pg".to_string())])),
                    ..Default::default()
                },
                container: None,
                command: vec!["psql".into()],
                timeout: None,
            },
        }),
        ..restore_selecting(&["postgres.sql"])
    };
    let err = validate_restore(&spec).unwrap_err();
    assert!(
        matches!(err, ValidationError::MutuallyExclusive { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("Fix:"), "{err}");
}
