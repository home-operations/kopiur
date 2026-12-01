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
