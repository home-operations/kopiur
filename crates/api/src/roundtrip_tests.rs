//! Proves the `CustomResource` derive + schemars-1 + k8s-openapi-type-reuse
//! pattern works end to end against the exact YAML shapes in ADR §3.1.
use super::*;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

#[test]
fn repository_crd_metadata_is_correct() {
    let crd = Repository::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "Repository");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

#[test]
fn repository_s3_roundtrip_matches_adr_shape() {
    // Mirrors ADR §3.1 / §5.1.
    let yaml = r#"
backend:
  s3:
    bucket: my-backups
    prefix: prod/
    endpoint: s3.us-east-1.amazonaws.com
    region: us-east-1
    auth:
      secretRef:
        name: nas-primary-creds
encryption:
  passwordSecretRef:
    name: nas-primary-creds
    key: KOPIA_PASSWORD
create:
  enabled: true
"#;
    let spec: RepositorySpec = from_yaml(yaml);
    // The backend is exactly one variant — the type system guarantees it.
    match &spec.backend {
        Backend::S3(s3) => {
            assert_eq!(s3.bucket, "my-backups");
            assert_eq!(s3.prefix.as_deref(), Some("prod/"));
        }
        other => panic!("expected S3 backend, got {}", other.kind_str()),
    }
    // Round-trip: serialize back and re-parse, assert structural equality.
    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn backend_is_externally_tagged() {
    let spec: RepositorySpec = from_yaml(
        "backend:\n  filesystem:\n    path: /repo\nencryption:\n  passwordSecretRef:\n    name: s\n",
    );
    assert_eq!(spec.backend.kind_str(), "Filesystem");
    let v = serde_json::to_value(&spec.backend).unwrap();
    assert_eq!(v["filesystem"]["path"], "/repo");
}

#[test]
fn filesystem_repo_volume_pvc_is_externally_tagged() {
    // `volume: { pvc: { name } }` — the externally-tagged RepoVolume wire shape.
    let spec: RepositorySpec = from_yaml(
        "backend:\n  filesystem:\n    path: /repo\n    volume:\n      pvc:\n        name: nas-repo\nencryption:\n  passwordSecretRef:\n    name: s\n",
    );
    let Backend::Filesystem(fs) = &spec.backend else {
        panic!("expected filesystem backend");
    };
    match fs.volume.as_ref().expect("volume present") {
        RepoVolume::Pvc(p) => assert_eq!(p.name, "nas-repo"),
        other => panic!("expected pvc volume, got {}", other.kind_str()),
    }
    // Round-trips through JSON under the camelCase `pvc` key.
    let v = serde_json::to_value(&spec.backend).unwrap();
    assert_eq!(v["filesystem"]["volume"]["pvc"]["name"], "nas-repo");
}

#[test]
fn filesystem_repo_volume_nfs_is_externally_tagged() {
    // `volume: { nfs: { server, path } }` — inline NFS repo, no PVC.
    let spec: RepositorySpec = from_yaml(
        "backend:\n  filesystem:\n    path: /repo\n    volume:\n      nfs:\n        server: nas.lan\n        path: /export/kopia\nencryption:\n  passwordSecretRef:\n    name: s\n",
    );
    let Backend::Filesystem(fs) = &spec.backend else {
        panic!("expected filesystem backend");
    };
    match fs.volume.as_ref().expect("volume present") {
        RepoVolume::Nfs(n) => {
            assert_eq!(n.server, "nas.lan");
            assert_eq!(n.path, "/export/kopia");
        }
        other => panic!("expected nfs volume, got {}", other.kind_str()),
    }
    let v = serde_json::to_value(&spec.backend).unwrap();
    assert_eq!(v["filesystem"]["volume"]["nfs"]["server"], "nas.lan");
    assert_eq!(v["filesystem"]["volume"]["nfs"]["path"], "/export/kopia");
}

#[test]
fn repository_workload_identity_roundtrips() {
    // The cloud-IAM backends accept `auth.workloadIdentity` instead of a
    // Secret (ADR §4.11); the wire key is camelCase.
    for (backend_yaml, kind) in [
        ("s3:\n    bucket: b", "S3"),
        (
            "azure:\n    container: c\n    storageAccount: acct",
            "Azure",
        ),
        ("gcs:\n    bucket: b", "Gcs"),
    ] {
        let yaml = format!(
            "backend:\n  {backend_yaml}\n    auth:\n      workloadIdentity:\n        serviceAccountName: backup-mover\nencryption:\n  passwordSecretRef:\n    name: s\n",
        );
        let spec: RepositorySpec = from_yaml(&yaml);
        assert_eq!(spec.backend.kind_str(), kind);
        let (wi, _) = crate::creds::backend_workload_identity(&spec.backend)
            .unwrap_or_else(|| panic!("{kind} carries the workload identity"));
        assert_eq!(wi.service_account_name, "backup-mover");
        // Round-trip: serialize back and re-parse, assert structural equality.
        let json = serde_json::to_value(&spec).expect("serialize");
        let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
        assert_eq!(spec, reparsed);
    }
}

#[test]
fn workload_identity_is_unrepresentable_on_secret_only_backends() {
    // B2/SFTP/WebDAV have no cloud IAM plane, so their `auth` is the
    // Secret-only type and the generated CRD schema must NOT offer
    // `workloadIdentity` there (the API server prunes it) while the
    // cloud-IAM backends must.
    let crd = Repository::crd();
    let schema = serde_json::to_value(
        crd.spec.versions[0]
            .schema
            .as_ref()
            .and_then(|s| s.open_api_v3_schema.as_ref())
            .expect("repository CRD has a schema"),
    )
    .expect("schema serializes");
    let backend = &schema["properties"]["spec"]["properties"]["backend"]["properties"];
    for cloud in ["s3", "azure", "gcs"] {
        assert!(
            !backend[cloud]["properties"]["auth"]["properties"]["workloadIdentity"].is_null(),
            "{cloud} must offer auth.workloadIdentity"
        );
    }
    for secret_only in ["b2", "sftp", "webDav"] {
        assert!(
            backend[secret_only]["properties"]["auth"]["properties"]["workloadIdentity"].is_null(),
            "{secret_only} must NOT offer auth.workloadIdentity"
        );
        assert!(
            !backend[secret_only]["properties"]["auth"]["properties"]["secretRef"].is_null(),
            "{secret_only} keeps auth.secretRef"
        );
    }
}

#[test]
fn backup_config_nfs_source_roundtrips() {
    use crate::SnapshotPolicySpec;
    let spec: SnapshotPolicySpec = from_yaml(
        "repository:\n  name: repo\nsources:\n  - nfs:\n      server: expanse.internal\n      path: /mnt/eros/Media\n",
    );
    let src = &spec.sources[0];
    let nfs = src.nfs.as_ref().expect("nfs source present");
    assert_eq!(nfs.server, "expanse.internal");
    assert_eq!(nfs.path, "/mnt/eros/Media");
    assert!(src.pvc.is_none() && src.pvc_selector.is_none());
}

#[test]
fn unknown_backend_variant_is_rejected() {
    let value: serde_json::Value = serde_saphyr::from_str("dropbox:\n  bucket: x\n").unwrap();
    let err = serde_json::from_value::<Backend>(value);
    assert!(
        err.is_err(),
        "unknown backend variant must fail to deserialize"
    );
}
