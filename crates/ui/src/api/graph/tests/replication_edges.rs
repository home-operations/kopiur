//! Replication and seed edges, and the non-secret location labels a bare backend gets.

use super::*;

#[test]
fn a_bare_destination_backend_is_labelled_with_its_location_and_no_secret() {
    let graph = built();
    let backend = graph
        .nodes
        .iter()
        .find(|n| n.id == "Backend/media/blobsync")
        .unwrap();
    assert_eq!(backend.kind, NodeKind::Backend);
    assert_eq!(backend.backend_kind.as_deref(), Some("S3"));
    assert_eq!(backend.label, "S3 dr-bucket/nas/");
    assert!(
        !backend.label.contains("Secret") && !backend.label.contains("password"),
        "a backend label carries location only: {}",
        backend.label
    );
}

#[test]
fn an_unfinished_seed_is_a_pending_edge() {
    let unseeded: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: restoring, namespace: media }
spec:
  backend: { filesystem: { path: /restore } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
  seed:
    from:
      repository: { kind: Repository, name: nas }
"#,
    );
    let mut all = fixture().repositories;
    all.push(Arc::new(unseeded));
    let graph = build(&GraphInputs {
        repositories: &all,
        cluster_repositories: &[],
        policies: &[],
        snapshot_replications: &[],
        repository_replications: &[],
        maintenances: &[],
        listed: &all_listed(),
        now: Utc::now(),
    });
    let edge = graph
        .edges
        .iter()
        .find(|e| e.to == "Repository/media/restoring")
        .expect("an unfinished seed still draws its provenance");
    assert_eq!(edge.kind, EdgeKind::Seed);
    assert_eq!(edge.health, Health::Pending);
}

#[test]
fn a_blob_mode_seed_draws_no_edge_because_a_bare_backend_is_not_a_node() {
    let blob_seeded: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: fromblob, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
  seed:
    from:
      backend: { s3: { bucket: old-backups } }
"#,
    );
    let repos = vec![Arc::new(blob_seeded)];
    let graph = build(&GraphInputs {
        repositories: &repos,
        cluster_repositories: &[],
        policies: &[],
        snapshot_replications: &[],
        repository_replications: &[],
        maintenances: &[],
        listed: &all_listed(),
        now: Utc::now(),
    });
    assert!(
        graph.edges.is_empty(),
        "a blob seed reads storage, not another repository: {:?}",
        graph.edges
    );
}

#[test]
fn every_backend_variant_has_a_non_secret_location() {
    let cases = [
        (r#"{ "s3": { "bucket": "b", "prefix": "p/" } }"#, "b/p/"),
        (r#"{ "azure": { "container": "c" } }"#, "c/"),
        (r#"{ "gcs": { "bucket": "g" } }"#, "g/"),
        (r#"{ "b2": { "bucket": "b2b" } }"#, "b2b/"),
        (r#"{ "filesystem": { "path": "/repo" } }"#, "/repo"),
        (r#"{ "sftp": { "host": "h", "path": "/p" } }"#, "h:/p"),
        (
            r#"{ "webDav": { "url": "https://dav/x" } }"#,
            "https://dav/x",
        ),
        (
            r#"{ "rclone": { "remotePath": "rem:bucket" } }"#,
            "rem:bucket",
        ),
        (r#"{ "gdrive": { "folderId": "fid" } }"#, "fid"),
    ];
    for (json, expected) in cases {
        let backend: DirectBackend = serde_json::from_str(json).expect(json);
        assert_eq!(backend_location(&backend), expected, "for {json}");
    }
}
