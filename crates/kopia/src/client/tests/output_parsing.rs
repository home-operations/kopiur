//! Reading kopia output: JSON extraction past progress lines, and the
//! stable op label for every command variant.

use super::*;

#[test]
fn extract_json_skips_leading_progress() {
    let out = "Snapshotting root@host:/p ...\n{\"id\":\"abc\"}\n";
    assert_eq!(extract_json(out), Some("{\"id\":\"abc\"}"));
}

#[test]
fn extract_json_array() {
    assert_eq!(
        extract_json("[\n {\"id\":\"x\"}\n]"),
        Some("[\n {\"id\":\"x\"}\n]")
    );
}

#[test]
fn extract_json_none_when_no_brace() {
    assert_eq!(extract_json("Finished quick maintenance.\n"), None);
}

#[test]
fn kind_str_covers_every_variant() {
    // Exhaustiveness witness: each variant yields a distinct, stable string.
    let all = [
        ConnectSpec::Filesystem { path: "/r".into() },
        ConnectSpec::S3 {
            bucket: "b".into(),
            endpoint: None,
            prefix: None,
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            root_ca_pem: None,
        },
        ConnectSpec::Azure {
            container: "c".into(),
            storage_account: None,
            prefix: None,
        },
        ConnectSpec::Gcs {
            bucket: "b".into(),
            prefix: None,
            credentials_file: None,
        },
        ConnectSpec::B2 {
            bucket: "b".into(),
            prefix: None,
        },
        ConnectSpec::Sftp {
            host: "h".into(),
            path: "/p".into(),
            port: None,
            username: None,
            keyfile: None,
            known_hosts: None,
        },
        ConnectSpec::WebDav { url: "u".into() },
        ConnectSpec::Rclone {
            remote_path: "r".into(),
            config_file: None,
            startup_timeout: None,
        },
        ConnectSpec::Gdrive {
            folder_id: "f".into(),
            credentials_file: None,
        },
        ConnectSpec::FromConfig {
            file: None,
            token: None,
        },
        ConnectSpec::Server {
            url: "u".into(),
            fingerprint: None,
        },
    ];
    let kinds: Vec<&str> = all.iter().map(|s| s.kind_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "filesystem",
            "s3",
            "azure",
            "gcs",
            "b2",
            "sftp",
            "webdav",
            "rclone",
            "gdrive",
            "from-config",
            "server"
        ]
    );
}
