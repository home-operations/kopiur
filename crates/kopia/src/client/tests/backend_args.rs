//! `backend_args`: one assertion per `ConnectSpec` backend variant.

use super::*;

#[test]
fn filesystem_backend_args() {
    let spec = ConnectSpec::Filesystem {
        path: PathBuf::from("/repo"),
    };
    assert_eq!(spec.backend_args(), vec!["filesystem", "--path", "/repo"]);
}

#[test]
fn s3_backend_args_minimal() {
    let spec = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: None,
    };
    assert_eq!(spec.backend_args(), vec!["s3", "--bucket", "b"]);
}

#[test]
fn s3_backend_args_ambient_credentials_pass_empty_key_flags() {
    // Workload identity: kopia 0.23 requires --access-key/--secret-access-key
    // at flag-parse time, but its storage layer skips empty static creds and
    // falls through minio-go's ambient chain (IRSA / Pod Identity / IMDS).
    // The flags must be the exact `=`-joined empty tokens.
    let spec = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: Some("us-east-1".into()),
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: true,
        root_ca_pem: None,
    };
    assert_eq!(
        spec.backend_args(),
        vec![
            "s3",
            "--bucket",
            "b",
            "--region",
            "us-east-1",
            "--access-key=",
            "--secret-access-key=",
        ]
    );
}

#[test]
fn s3_backend_args_full() {
    let spec = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: Some("https://minio".into()),
        prefix: Some("kopiur/".into()),
        region: Some("us-east-1".into()),
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: None,
    };
    assert_eq!(
        spec.backend_args(),
        vec![
            "s3",
            "--bucket",
            "b",
            "--endpoint",
            "https://minio",
            "--prefix",
            "kopiur/",
            "--region",
            "us-east-1"
        ]
    );
}

#[test]
fn s3_backend_args_root_ca_pem_emits_base64_flag_only_when_set() {
    use base64::Engine as _;
    const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIBfake\n-----END CERTIFICATE-----\n";
    // Set: the PEM rides argv base64-encoded (`--root-ca-pem-base64`) — a CA
    // certificate is public key material, and kopia persists it into the
    // connection config so every subsequent verb (including the exec'd
    // server) inherits the trust without re-passing the flag.
    let spec = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: Some("https://minio.internal".into()),
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: Some(PEM.into()),
    };
    let args = spec.backend_args();
    let flag_at = args
        .iter()
        .position(|a| a == "--root-ca-pem-base64")
        .expect("--root-ca-pem-base64 must be emitted when the CA is set");
    assert_eq!(
        args[flag_at + 1],
        base64::engine::general_purpose::STANDARD.encode(PEM),
        "the flag value must be the standard-base64 of the exact PEM"
    );

    // None: no such flag — TLS verification stays on the system trust store.
    let plain = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: Some("https://minio.internal".into()),
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: None,
    };
    assert!(
        !plain
            .backend_args()
            .iter()
            .any(|a| a.contains("--root-ca-pem")),
        "no CA flag may appear when root_ca_pem is None: {:?}",
        plain.backend_args()
    );
}

#[test]
fn s3_backend_args_disable_tls_flags() {
    // Plain-HTTP endpoint (in-cluster MinIO/RustFS): emit --disable-tls.
    let spec = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: Some("minio:9000".into()),
        prefix: None,
        region: None,
        disable_tls: true,
        disable_tls_verification: true,
        ambient_credentials: false,
        root_ca_pem: None,
    };
    let args = spec.backend_args();
    assert!(args.contains(&"--disable-tls".to_string()));
    assert!(args.contains(&"--disable-tls-verification".to_string()));
}

// --- backend_args: one assertion per backend variant. A new ConnectSpec
// variant must be added here (and to kind_str) or these tests fail to cover
// it, preserving the "every backend is wired" guarantee. ---

#[test]
fn azure_backend_args() {
    let spec = ConnectSpec::Azure {
        container: "c".into(),
        storage_account: Some("acct".into()),
        prefix: Some("p/".into()),
    };
    assert_eq!(
        spec.backend_args(),
        vec![
            "azure",
            "--container",
            "c",
            "--storage-account",
            "acct",
            "--prefix",
            "p/"
        ]
    );
    // Optional fields omitted when None.
    let minimal = ConnectSpec::Azure {
        container: "c".into(),
        storage_account: None,
        prefix: None,
    };
    assert_eq!(minimal.backend_args(), vec!["azure", "--container", "c"]);
}

#[test]
fn gcs_and_b2_backend_args() {
    assert_eq!(
        ConnectSpec::Gcs {
            bucket: "b".into(),
            prefix: Some("k/".into()),
            credentials_file: None,
        }
        .backend_args(),
        vec!["gcs", "--bucket", "b", "--prefix", "k/"]
    );
    // The materialized service-account JSON path becomes `--credentials-file`.
    assert_eq!(
        ConnectSpec::Gcs {
            bucket: "b".into(),
            prefix: None,
            credentials_file: Some("/var/cache/kopia/creds/gcs.json".into()),
        }
        .backend_args(),
        vec![
            "gcs",
            "--bucket",
            "b",
            "--credentials-file",
            "/var/cache/kopia/creds/gcs.json"
        ]
    );
    assert_eq!(
        ConnectSpec::B2 {
            bucket: "b".into(),
            prefix: None
        }
        .backend_args(),
        vec!["b2", "--bucket", "b"]
    );
}

#[test]
fn sftp_backend_args() {
    let spec = ConnectSpec::Sftp {
        host: "h".into(),
        path: "/repo".into(),
        port: Some(2222),
        username: Some("u".into()),
        keyfile: Some("/keys/id".into()),
        known_hosts: Some("/keys/known_hosts".into()),
    };
    assert_eq!(
        spec.backend_args(),
        vec![
            "sftp",
            "--host",
            "h",
            "--path",
            "/repo",
            "--port",
            "2222",
            "--username",
            "u",
            "--keyfile",
            "/keys/id",
            "--known-hosts",
            "/keys/known_hosts"
        ]
    );
}

#[test]
fn webdav_rclone_gdrive_backend_args() {
    assert_eq!(
        ConnectSpec::WebDav {
            url: "https://dav".into()
        }
        .backend_args(),
        vec!["webdav", "--url", "https://dav"]
    );
    assert_eq!(
        ConnectSpec::Rclone {
            remote_path: "r:bucket".into(),
            config_file: None,
            startup_timeout: None,
        }
        .backend_args(),
        vec!["rclone", "--remote-path", "r:bucket"]
    );
    // The materialized rclone.conf path is forwarded to rclone via --rclone-args,
    // and the startup timeout is kopia's own connect flag (not an rclone arg).
    assert_eq!(
        ConnectSpec::Rclone {
            remote_path: "r:bucket".into(),
            config_file: Some("/var/cache/kopia/creds/rclone.conf".into()),
            startup_timeout: Some("2m".into()),
        }
        .backend_args(),
        vec![
            "rclone",
            "--remote-path",
            "r:bucket",
            // One token: a separate `--config=…` value would be misparsed as a flag.
            "--rclone-args=--config=/var/cache/kopia/creds/rclone.conf",
            "--rclone-startup-timeout=2m"
        ]
    );
    assert_eq!(
        ConnectSpec::Gdrive {
            folder_id: "fid".into(),
            credentials_file: None,
        }
        .backend_args(),
        vec!["gdrive", "--folder-id", "fid"]
    );
    // The materialized service-account JSON path is passed via --credentials-file.
    assert_eq!(
        ConnectSpec::Gdrive {
            folder_id: "fid".into(),
            credentials_file: Some("/var/cache/kopia/creds/gdrive-credentials.json".into()),
        }
        .backend_args(),
        vec![
            "gdrive",
            "--folder-id",
            "fid",
            "--credentials-file",
            "/var/cache/kopia/creds/gdrive-credentials.json"
        ]
    );
}

#[test]
fn from_config_and_server_backend_args() {
    assert_eq!(
        ConnectSpec::FromConfig {
            file: Some("/c.conf".into()),
            token: None
        }
        .backend_args(),
        vec!["from-config", "--file", "/c.conf"]
    );
    assert_eq!(
        ConnectSpec::Server {
            url: "https://srv".into(),
            fingerprint: Some("ab12".into())
        }
        .backend_args(),
        vec![
            "server",
            "--url",
            "https://srv",
            "--server-cert-fingerprint",
            "ab12"
        ]
    );
}
