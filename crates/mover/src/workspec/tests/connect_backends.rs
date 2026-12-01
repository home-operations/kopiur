//! Connect specs: repository backends convert to kopia connect specs and
//! round-trip (S3 ambient credentials, CA bundles, Azure).

use super::*;

#[test]
fn connect_spec_conversion() {
    let fs = RepositoryConnect::Filesystem {
        path: "/repo".into(),
    };
    assert_eq!(
        fs.to_connect_spec(),
        kopiur_kopia::ConnectSpec::Filesystem {
            path: "/repo".into()
        }
    );
    let s3 = RepositoryConnect::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: Some("r".into()),
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        ca_bundle_pem: None,
    };
    assert_eq!(
        s3.to_connect_spec(),
        kopiur_kopia::ConnectSpec::S3 {
            bucket: "b".into(),
            endpoint: None,
            prefix: None,
            region: Some("r".into()),
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            root_ca_pem: None,
        }
    );
}

#[test]
fn object_store_backends_convert_and_roundtrip() {
    use kopiur_kopia::ConnectSpec;
    // One representative per non-trivial backend: assert both the wire
    // round-trip and the conversion to the kopia client spec.
    let cases: Vec<(RepositoryConnect, ConnectSpec)> = vec![
        (
            RepositoryConnect::Azure {
                container: "c".into(),
                storage_account: Some("acct".into()),
                prefix: None,
            },
            ConnectSpec::Azure {
                container: "c".into(),
                storage_account: Some("acct".into()),
                prefix: None,
            },
        ),
        (
            RepositoryConnect::Gcs {
                bucket: "b".into(),
                prefix: Some("p/".into()),
            },
            ConnectSpec::Gcs {
                bucket: "b".into(),
                prefix: Some("p/".into()),
                credentials_file: None,
            },
        ),
        (
            RepositoryConnect::B2 {
                bucket: "b".into(),
                prefix: None,
            },
            ConnectSpec::B2 {
                bucket: "b".into(),
                prefix: None,
            },
        ),
        (
            RepositoryConnect::Sftp {
                host: "h".into(),
                path: "/r".into(),
                port: Some(2222),
                username: Some("u".into()),
                keyfile: Some("/k".into()),
            },
            ConnectSpec::Sftp {
                host: "h".into(),
                path: "/r".into(),
                port: Some(2222),
                username: Some("u".into()),
                keyfile: Some("/k".into()),
                known_hosts: None,
            },
        ),
        (
            RepositoryConnect::WebDav {
                url: "https://dav".into(),
            },
            ConnectSpec::WebDav {
                url: "https://dav".into(),
            },
        ),
        (
            RepositoryConnect::Rclone {
                remote_path: "r:bucket".into(),
                startup_timeout: Some("2m".into()),
            },
            ConnectSpec::Rclone {
                remote_path: "r:bucket".into(),
                config_file: None,
                startup_timeout: Some("2m".into()),
            },
        ),
        (
            RepositoryConnect::Gdrive {
                folder_id: "fid".into(),
            },
            ConnectSpec::Gdrive {
                folder_id: "fid".into(),
                credentials_file: None,
            },
        ),
    ];
    for (wire, expected_spec) in cases {
        // Wire round-trip (externally tagged, camelCase).
        let json = serde_json::to_string(&wire).unwrap();
        let back: RepositoryConnect = serde_json::from_str(&json).unwrap();
        assert_eq!(back, wire, "round-trip for {json}");
        // Conversion to the kopia client spec.
        assert_eq!(wire.to_connect_spec(), expected_spec);
    }
}

#[test]
fn azure_wire_shape_is_external_camel_case() {
    let wire = RepositoryConnect::Azure {
        container: "c".into(),
        storage_account: Some("acct".into()),
        prefix: None,
    };
    let v: serde_json::Value = serde_json::to_value(&wire).unwrap();
    assert!(v["azure"]["container"].is_string());
    assert_eq!(v["azure"]["storageAccount"], "acct");
    // prefix omitted when None.
    assert!(v["azure"].get("prefix").is_none());
}

#[test]
fn s3_ambient_credentials_roundtrips_and_defaults_false() {
    // Workload identity travels the wire as `ambientCredentials: true` and
    // reaches the kopia spec.
    let wire = RepositoryConnect::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: true,
        ca_bundle_pem: None,
    };
    let v: serde_json::Value = serde_json::to_value(&wire).unwrap();
    assert_eq!(v["s3"]["ambientCredentials"], true);
    let back: RepositoryConnect = serde_json::from_value(v).unwrap();
    assert_eq!(back, wire);
    match back.to_connect_spec() {
        kopiur_kopia::ConnectSpec::S3 {
            ambient_credentials,
            ..
        } => assert!(ambient_credentials),
        other => panic!("expected S3, got {other:?}"),
    }

    // Back-compat: a work-spec ConfigMap written before the field existed
    // (no `ambientCredentials` key) still parses, defaulting to static keys.
    let legacy = serde_json::json!({ "s3": { "bucket": "b" } });
    let parsed: RepositoryConnect = serde_json::from_value(legacy).unwrap();
    match &parsed {
        RepositoryConnect::S3 {
            ambient_credentials,
            ..
        } => assert!(!ambient_credentials),
        other => panic!("expected S3, got {other:?}"),
    }
    // And `false` stays off the wire, so legacy movers can read new specs too.
    let v = serde_json::to_value(&parsed).unwrap();
    assert!(v["s3"].get("ambientCredentials").is_none());
}

#[test]
fn s3_ca_bundle_pem_roundtrips_and_reaches_the_kopia_connect_spec() {
    const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIBfake\n-----END CERTIFICATE-----\n";
    // The resolved PEM travels the wire as `caBundlePem` (content, never a
    // ConfigMap reference — the mover has no ConfigMap access).
    let wire = RepositoryConnect::S3 {
        bucket: "b".into(),
        endpoint: Some("https://minio.internal".into()),
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        ca_bundle_pem: Some(PEM.into()),
    };
    let v: serde_json::Value = serde_json::to_value(&wire).unwrap();
    assert_eq!(v["s3"]["caBundlePem"], PEM);
    let back: RepositoryConnect = serde_json::from_value(v).unwrap();
    assert_eq!(back, wire);
    // …and it reaches the kopia connect spec's `root_ca_pem`, the single
    // path to `--root-ca-pem-base64` for EVERY verb (kopia persists it in the
    // connection config at connect time).
    match back.to_connect_spec() {
        kopiur_kopia::ConnectSpec::S3 { root_ca_pem, .. } => {
            assert_eq!(root_ca_pem.as_deref(), Some(PEM));
        }
        other => panic!("expected S3, got {other:?}"),
    }

    // Back-compat: a work spec written before the field existed still parses
    // (defaults to None — no CA, exactly the old behavior)…
    let legacy = serde_json::json!({ "s3": { "bucket": "b" } });
    let parsed: RepositoryConnect = serde_json::from_value(legacy).unwrap();
    match &parsed {
        RepositoryConnect::S3 { ca_bundle_pem, .. } => assert_eq!(*ca_bundle_pem, None),
        other => panic!("expected S3, got {other:?}"),
    }
    // …and `None` stays OFF the wire, so legacy movers can read new specs too.
    let v = serde_json::to_value(&parsed).unwrap();
    assert!(v["s3"].get("caBundlePem").is_none());
}
