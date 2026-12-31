use super::*;
use kopiur_api::backend::FilesystemBackend;

#[test]
fn filesystem_path_and_pvc_extracted() {
    use kopiur_api::backend::{PvcVolume, RepoVolume};
    let b = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: Some(RepoVolume::Pvc(PvcVolume {
            name: "repo-pvc".into(),
        })),
    });
    assert_eq!(filesystem_repo_path(&b).as_deref(), Some("/repo"));
    assert_eq!(
        filesystem_repo_mount_source(&b),
        Some(MountSource::Pvc {
            claim_name: "repo-pvc".into()
        })
    );
}

#[test]
fn filesystem_nfs_volume_extracted() {
    use kopiur_api::backend::{NfsVolume, RepoVolume};
    let b = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: Some(RepoVolume::Nfs(NfsVolume {
            server: "nas.lan".into(),
            path: "/export/kopia".into(),
        })),
    });
    assert_eq!(filesystem_repo_path(&b).as_deref(), Some("/repo"));
    assert_eq!(
        filesystem_repo_mount_source(&b),
        Some(MountSource::Nfs {
            server: "nas.lan".into(),
            path: "/export/kopia".into(),
        })
    );
}

#[test]
fn s3_backend_has_no_filesystem_path() {
    use kopiur_api::backend::S3Backend;
    let b = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: None,
        tls: None,
    });
    assert_eq!(filesystem_repo_path(&b), None);
    assert_eq!(filesystem_repo_mount_source(&b), None);
}

#[test]
fn s3_workload_identity_maps_to_ambient_credentials() {
    use kopiur_api::backend::{BackendAuth, S3Backend, WorkloadIdentity};
    let s3 = |auth: Option<BackendAuth>| {
        Backend::S3(S3Backend {
            bucket: "b".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth,
            tls: None,
        })
    };
    let wi = s3(Some(BackendAuth {
        secret_ref: None,
        workload_identity: Some(WorkloadIdentity {
            service_account_name: "backup-mover".into(),
        }),
    }));
    match backend_to_direct_connect(&wi, None).unwrap() {
        DirectConnect::S3 {
            ambient_credentials,
            ..
        } => assert!(ambient_credentials, "workload identity ⇒ ambient chain"),
        other => panic!("expected S3, got {other:?}"),
    }
    // Static-Secret and auth-less repos keep the env-key path.
    for backend in [
        s3(None),
        s3(Some(BackendAuth {
            secret_ref: Some(kopiur_api::common::SecretRef {
                name: "creds".into(),
                namespace: None,
            }),
            workload_identity: None,
        })),
    ] {
        match backend_to_direct_connect(&backend, None).unwrap() {
            DirectConnect::S3 {
                ambient_credentials,
                ..
            } => assert!(!ambient_credentials),
            other => panic!("expected S3, got {other:?}"),
        }
    }
}

// --- backend_to_repository_connect: every CRD Backend variant must map to a
// mover RepositoryConnect (no silent reject). A new Backend variant fails to
// compile in the mapping until handled. ---

#[test]
fn every_backend_maps_to_a_repository_connect() {
    use kopiur_api::backend::{
        AzureBackend, B2Backend, FilesystemBackend, GcsBackend, GdriveBackend, RcloneBackend,
        S3Backend, SftpBackend, WebDavBackend,
    };
    let cases = vec![
        Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        Backend::S3(S3Backend {
            bucket: "b".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        Backend::Azure(AzureBackend {
            container: "c".into(),
            prefix: None,
            storage_account: Some("acct".into()),
            auth: None,
        }),
        Backend::Gcs(GcsBackend {
            bucket: "b".into(),
            prefix: None,
            auth: None,
        }),
        Backend::B2(B2Backend {
            bucket: "b".into(),
            prefix: None,
            auth: None,
        }),
        Backend::Sftp(SftpBackend {
            host: "h".into(),
            path: "/r".into(),
            port: Some(22),
            username: Some("u".into()),
            auth: None,
        }),
        Backend::WebDav(WebDavBackend {
            url: "https://dav".into(),
            auth: None,
        }),
        Backend::Rclone(RcloneBackend {
            remote_path: "r:bucket".into(),
            config_secret_ref: None,
            startup_timeout: None,
        }),
        Backend::Gdrive(GdriveBackend {
            folder_id: "fid".into(),
            credentials_secret_ref: None,
        }),
    ];
    // Each maps without panicking and converts cleanly to a kopia ConnectSpec
    // whose discriminant matches the backend kind.
    for backend in cases {
        let direct = backend_to_direct_connect(&backend, None).unwrap();
        let spec = direct.to_connect_spec();
        let want = match backend.kind_str() {
            "WebDav" => "webdav",
            other => &other.to_ascii_lowercase(),
        };
        assert_eq!(spec.kind_str(), want, "backend {}", backend.kind_str());
        assert_eq!(
            backend_to_repository_connect(&backend, RepositoryMode::ReadOnly, None).unwrap(),
            direct.into()
        );
    }
}

#[test]
fn filesystem_repo_volume_read_only_follows_access() {
    use crate::workspec::RepositoryAccess;
    use kopiur_api::backend::{NfsVolume, PvcVolume, RepoVolume, S3Backend};
    let fs = |volume: Option<RepoVolume>| {
        Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume,
        })
    };
    let pvc = fs(Some(RepoVolume::Pvc(PvcVolume {
        name: "repo-pvc".into(),
    })));
    let nfs = fs(Some(RepoVolume::Nfs(NfsVolume {
        server: "nas.lan".into(),
        path: "/export/kopia".into(),
    })));
    for b in [&pvc, &nfs] {
        let rw = filesystem_repo_volume(b, RepositoryAccess::ReadWrite).expect("rw volume");
        assert!(!rw.read_only, "ReadWrite access mounts writable");
        assert_eq!(rw.source, filesystem_repo_mount_source(b).unwrap());
        assert_eq!(Some(rw.mount_path), filesystem_repo_path(b));
        let ro = filesystem_repo_volume(b, RepositoryAccess::ReadOnly).expect("ro volume");
        assert!(ro.read_only, "ReadOnly access mounts read-only");
        assert_eq!(Some(ro.mount_path), filesystem_repo_path(b));
    }
    // A bare-path filesystem repo and an object store mount nothing.
    assert_eq!(
        filesystem_repo_volume(&fs(None), RepositoryAccess::ReadWrite),
        None
    );
    let s3 = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: None,
        tls: None,
    });
    assert_eq!(
        filesystem_repo_volume(&s3, RepositoryAccess::ReadOnly),
        None
    );
}

fn server(extra: serde_json::Value) -> Backend {
    let mut block = serde_json::json!({
        "url": "https://Kopia:51515/",
        "login": { "username": "u", "hostname": "h", "passwordSecretRef": { "name": "login" } },
    });
    block
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(serde_json::json!({ "kopiaServer": block })).unwrap()
}

#[test]
fn a_kopia_server_maps_to_a_login_and_mounts_nothing() {
    let pin = ["AB"; 32].join(":");
    let pem = "-----BEGIN CERTIFICATE-----";
    for (extra, trust, identity) in [
        (
            serde_json::json!({}),
            serde_json::json!({ "systemRoots": {} }),
            "PerPolicy",
        ),
        (
            serde_json::json!({
                "trust": { "fingerprint": { "sha256": pin } }, "snapshotIdentity": "Login",
            }),
            serde_json::json!({ "fingerprint": { "sha256": "ab".repeat(32) } }),
            "Login",
        ),
        (
            serde_json::json!({ "trust": { "caBundle": { "name": "ca" } } }),
            serde_json::json!({ "caBundle": { "file": crate::env::SERVER_CA_FILE, "pem": pem } }),
            "PerPolicy",
        ),
    ] {
        let backend = server(extra);
        for mode in [RepositoryMode::ReadWrite, RepositoryMode::ReadOnly] {
            let connect = backend_to_repository_connect(&backend, mode, Some(pem.into())).unwrap();
            assert_eq!(
                serde_json::to_value(&connect).unwrap(),
                serde_json::json!({ "kopiaServer": {
                    "url": "https://kopia:51515",
                    "trust": trust,
                    "login": { "username": "u", "hostname": "h" },
                    "snapshotIdentity": identity,
                    "mode": mode,
                } })
            );
        }
        assert_eq!(filesystem_repo_path(&backend), None);
        assert!(filesystem_repo_mount_source(&backend).is_none());
        assert!(filesystem_repo_volume(&backend, RepositoryAccess::ReadWrite).is_none());
    }
}

#[test]
fn a_kopia_server_is_not_storage() {
    let refused = backend_to_direct_connect(&server(serde_json::json!({})), None).unwrap_err();
    let msg = refused.to_string();
    assert_eq!(kopiur_api::message_shape_issue(&msg), None, "{msg}");
    assert!(
        msg.contains("spec.backend.kopiaServer") && msg.contains("Fix: "),
        "{msg}"
    );
}

#[test]
fn a_malformed_kopia_server_is_a_typed_error() {
    let backend = server(serde_json::json!({ "url": "http://kopia:51515" }));
    let err = backend_to_repository_connect(&backend, RepositoryMode::ReadWrite, None).unwrap_err();
    assert!(
        matches!(
            err,
            ConnectError::Route(kopiur_api::RouteError::KopiaServer(_))
        ),
        "{err:?}"
    );
}

/// Refused here, before the content is in a work spec.
#[test]
fn a_ca_bundle_that_must_not_be_in_a_job_never_gets_there() {
    use crate::error::CaBundleError;
    let backend = server(serde_json::json!({ "trust": { "caBundle": { "name": "ca" } } }));
    let connect = |pem: Option<&str>| {
        backend_to_repository_connect(&backend, RepositoryMode::ReadWrite, pem.map(Into::into))
            .unwrap_err()
    };
    assert_eq!(connect(None), CaBundleError::Missing.into());
    let with_key = "-----BEGIN CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----";
    assert!(matches!(
        connect(Some(with_key)),
        ConnectError::CaBundle(CaBundleError::NotOnlyCertificates { .. })
    ));
}
