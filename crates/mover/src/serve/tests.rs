use super::*;

fn roundtrip(spec: &ServerWorkSpec) -> ServerWorkSpec {
    let json = serde_json::to_string_pretty(spec).unwrap();
    serde_json::from_str(&json).unwrap()
}

#[test]
fn password_auth_roundtrip_and_start_spec() {
    let spec = ServerWorkSpec {
        version: 1,
        repository: RepositoryConnect::S3 {
            bucket: "backups".into(),
            endpoint: Some("https://minio.local".into()),
            prefix: None,
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            ca_bundle_pem: None,
        },
        listen_port: 51515,
        auth: ServerAuthSpec::Password {
            username: "kopia".into(),
        },
        ui: true,
        read_only: false,
    };
    assert_eq!(roundtrip(&spec), spec);
    let start = spec.to_start_spec();
    assert_eq!(start.address, "0.0.0.0:51515");
    assert_eq!(
        start.auth,
        kopiur_kopia::ServerAuthMode::Password {
            username: "kopia".into()
        }
    );
    assert!(start.ui);
}

#[test]
fn none_auth_externally_tagged_and_converts() {
    let spec: ServerWorkSpec = serde_json::from_str(
        r#"{"repository":{"filesystem":{"path":"/repo"}},"listenPort":8080,"auth":{"none":{}}}"#,
    )
    .unwrap();
    assert_eq!(spec.version, 1, "version defaults");
    assert!(spec.ui, "ui defaults true");
    assert!(!spec.read_only, "read_only defaults false");
    assert_eq!(spec.auth.kind_str(), "None");
    assert_eq!(
        spec.to_start_spec().auth,
        kopiur_kopia::ServerAuthMode::None
    );
    // Wire shape is externally tagged.
    let v = serde_json::to_value(&spec).unwrap();
    assert!(v["auth"]["none"].is_object());
}

#[test]
fn read_only_roundtrips_and_is_camel_case() {
    let spec: ServerWorkSpec = serde_json::from_str(
            r#"{"repository":{"filesystem":{"path":"/repo"}},"listenPort":51515,"auth":{"none":{}},"readOnly":true}"#,
        )
        .unwrap();
    assert!(spec.read_only);
    let v = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["readOnly"], serde_json::json!(true));
}

#[test]
fn unknown_auth_variant_rejected() {
    let v: serde_json::Value = serde_json::from_str(
        r#"{"repository":{"filesystem":{"path":"/r"}},"listenPort":1,"auth":{"oauth":{}}}"#,
    )
    .unwrap();
    assert!(serde_json::from_value::<ServerWorkSpec>(v).is_err());
}
