use super::*;
use crate::testutil::from_yaml;

/// One representative of every direct backend, as a user writes it.
const EVERY_BACKEND: [(&str, &str); 9] = [
    (
        "S3",
        "s3: { bucket: b, prefix: p/, endpoint: e, region: r, auth: { secretRef: { name: s } }, \
         tls: { caBundleRef: { configMapName: ca } } }",
    ),
    (
        "Azure",
        "azure: { container: c, storageAccount: a, auth: { secretRef: { name: s } } }",
    ),
    (
        "Gcs",
        "gcs: { bucket: b, auth: { secretRef: { name: s } } }",
    ),
    ("B2", "b2: { bucket: b, auth: { secretRef: { name: s } } }"),
    (
        "Filesystem",
        "filesystem: { path: /repo, volume: { pvc: { name: v } } }",
    ),
    (
        "Sftp",
        "sftp: { host: h, path: /p, port: 2222, auth: { secretRef: { name: s } } }",
    ),
    (
        "WebDav",
        "webDav: { url: \"https://dav\", auth: { secretRef: { name: s } } }",
    ),
    (
        "Rclone",
        "rclone: { remotePath: \"r:p\", configSecretRef: { name: s } }",
    ),
    (
        "Gdrive",
        "gdrive: { folderId: f, credentialsSecretRef: { name: s } }",
    ),
];

#[test]
fn both_enums_read_and_write_the_same_wire_form() {
    for (kind, yaml) in EVERY_BACKEND {
        let backend: Backend = from_yaml(yaml);
        let direct: DirectBackend = from_yaml(yaml);
        assert_eq!(backend.kind_str(), kind);
        assert_eq!(direct.kind_str(), kind);
        assert_eq!(
            serde_json::to_value(&backend).unwrap(),
            serde_json::to_value(&direct).unwrap(),
            "{kind}"
        );
    }
}

#[test]
fn split_and_from_are_inverse() {
    for (kind, yaml) in EVERY_BACKEND {
        let backend: Backend = from_yaml(yaml);
        let direct: DirectBackend = from_yaml(yaml);
        assert_eq!(
            backend.split(),
            BackendRef::Direct(direct.clone()),
            "{kind}"
        );
        assert_eq!(Backend::from(direct), backend, "{kind}");
    }
}

#[test]
fn every_direct_accessor_agrees_with_backend() {
    for (kind, yaml) in EVERY_BACKEND {
        let backend: Backend = from_yaml(yaml);
        let direct: DirectBackend = from_yaml(yaml);
        assert_eq!(
            backend.auth_secret_ref(),
            direct.auth_secret_ref(),
            "{kind}"
        );
        assert_eq!(
            direct.auth_secret_ref().map(|s| s.name.as_str()),
            (kind != "Filesystem").then_some("s"),
            "{kind}"
        );
        assert_eq!(
            backend.tls_ca_bundle_ref(),
            direct.tls_ca_bundle_ref(),
            "{kind}"
        );
        assert_eq!(direct.tls_ca_bundle_ref().is_some(), kind == "S3", "{kind}");
        assert_eq!(
            direct.filesystem().is_some(),
            kind == "Filesystem",
            "{kind}"
        );
        assert!(!direct.connects_in_process(), "{kind}");
        assert_eq!(direct.workload_identity(), None, "{kind}");
    }
}

#[test]
fn the_positive_cases_are_reported_by_both_enums() {
    let wi = "s3: { bucket: b, auth: { workloadIdentity: { serviceAccountName: sa } } }";
    let (backend, direct): (Backend, DirectBackend) = (from_yaml(wi), from_yaml(wi));
    for found in [backend.workload_identity(), direct.workload_identity()] {
        let (identity, cloud) = found.expect("s3 workload identity");
        assert_eq!(identity.service_account_name, "sa");
        assert_eq!(cloud, WorkloadIdentityCloud::S3);
    }
    let bare = "filesystem: { path: /repo }";
    let (backend, direct): (Backend, DirectBackend) = (from_yaml(bare), from_yaml(bare));
    assert!(backend.connects_in_process());
    assert!(direct.connects_in_process());
}

#[test]
fn a_kopia_server_is_not_a_direct_backend() {
    let err = serde_json::from_value::<DirectBackend>(serde_json::json!({
        "kopiaServer": {
            "url": "https://kopia:51515",
            "login": {
                "username": "u", "hostname": "h",
                "passwordSecretRef": { "name": "s" }
            }
        }
    }))
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown variant `kopiaServer`"), "{err}");
}
