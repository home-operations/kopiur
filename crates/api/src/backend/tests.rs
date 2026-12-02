use super::*;
use crate::testutil::from_yaml;

#[test]
fn gdrive_backend_round_trips() {
    let b: Backend = from_yaml(
        r#"
gdrive:
  folderId: 0ABCDEF
  credentialsSecretRef: { name: gdrive-sa }
"#,
    );
    match &b {
        Backend::Gdrive(g) => {
            assert_eq!(g.folder_id, "0ABCDEF");
            assert_eq!(
                g.credentials_secret_ref.as_ref().map(|r| r.name.as_str()),
                Some("gdrive-sa")
            );
        }
        other => panic!("expected gdrive, got {other:?}"),
    }
    assert_eq!(b.kind_str(), "Gdrive");
    // Externally tagged, camelCase — the wire key is the variant, not `kind`.
    let json = serde_json::to_value(&b).unwrap();
    assert_eq!(json["gdrive"]["folderId"], "0ABCDEF");
}

#[test]
fn rclone_startup_timeout_round_trips() {
    let b: Backend = from_yaml(
        r#"
rclone:
  remotePath: "remote:bucket"
  startupTimeout: 2m
"#,
    );
    let Backend::Rclone(r) = &b else {
        panic!("expected rclone, got {b:?}")
    };
    assert_eq!(r.remote_path, "remote:bucket");
    assert_eq!(r.startup_timeout.as_deref(), Some("2m"));

    // Absent startupTimeout stays None and is omitted on the wire.
    let bare: Backend = from_yaml("rclone: { remotePath: \"remote:bucket\" }");
    let Backend::Rclone(r) = &bare else {
        panic!("expected rclone")
    };
    assert!(r.startup_timeout.is_none());
    let json = serde_json::to_value(&bare).unwrap();
    assert!(json["rclone"].get("startupTimeout").is_none());
}

#[test]
fn connects_in_process_exhaustive() {
    let fs =
        |volume: &str| -> Backend { from_yaml(&format!("filesystem: {{ path: /repo{volume} }}")) };
    let bare = fs("");
    assert!(
        bare.connects_in_process(),
        "bare-path filesystem: in-process"
    );
    assert_eq!(
        bare.in_process_filesystem().map(|f| f.path.as_str()),
        Some("/repo")
    );
    for volume_backed in [
        fs(", volume: { pvc: { name: repo-pvc } }"),
        fs(", volume: { nfs: { server: nas.lan, path: /export } }"),
    ] {
        assert!(!volume_backed.connects_in_process(), "{volume_backed:?}");
        assert!(volume_backed.in_process_filesystem().is_none());
    }
    // One representative of every other backend: never in-process.
    for yaml in [
        "s3: { bucket: b }",
        "azure: { container: c, storageAccount: a }",
        "gcs: { bucket: b }",
        "b2: { bucket: b, credentialsSecretRef: { name: s } }",
        "sftp: { host: h, path: /p, username: u, credentialsSecretRef: { name: s } }",
        "webDav: { url: \"https://dav\" }",
        "rclone: { remotePath: \"r:p\", configSecretRef: { name: s } }",
        "gdrive: { folderId: f, credentialsSecretRef: { name: s } }",
    ] {
        let b: Backend = from_yaml(yaml);
        assert!(
            !b.connects_in_process(),
            "{} must not be in-process",
            b.kind_str()
        );
    }
}
