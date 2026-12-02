use super::*;

fn write_temp(name: &str, content: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kopiur-io-test-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("manifest.yaml");
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn parse_volsync_keeps_only_volsync_and_preserves_namespace() {
    let path = write_temp(
        "mixed",
        "\
apiVersion: apps/v1
kind: Deployment
metadata: { name: ignore-me, namespace: media }
---
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app, namespace: media }
spec:
  kopia:
    repository: vs-kopia
---
apiVersion: volsync.backube/v1alpha1
kind: ReplicationDestination
metadata: { name: app-dst, namespace: db }
spec:
  restic:
    repository: vs-restic
",
    );
    let parsed = parse_volsync(&[path], "fallback").unwrap();
    assert_eq!(parsed.len(), 2, "{parsed:?}");
    assert_eq!(parsed[0].kind, VolsyncKind::Source);
    assert_eq!(parsed[0].namespace, "media");
    assert_eq!(parsed[0].name, "app");
    // The spec block round-trips through the Value path.
    assert_eq!(parsed[0].spec["kopia"]["repository"], "vs-kopia");
    assert_eq!(parsed[1].kind, VolsyncKind::Destination);
    assert_eq!(parsed[1].namespace, "db");
}

#[test]
fn parse_volsync_unwraps_a_kubectl_get_list() {
    // `kubectl get replicationsource -o yaml` wraps items in a List.
    let path = write_temp(
        "list",
        "\
apiVersion: v1
kind: List
items:
  - apiVersion: volsync.backube/v1alpha1
    kind: ReplicationSource
    metadata: { name: a, namespace: media }
    spec: { kopia: { repository: r1 } }
  - apiVersion: volsync.backube/v1alpha1
    kind: ReplicationSource
    metadata: { name: b, namespace: media }
    spec: { kopia: { repository: r2 } }
",
    );
    let parsed = parse_volsync(&[path], "fallback").unwrap();
    assert_eq!(parsed.len(), 2, "{parsed:?}");
    assert_eq!(parsed[0].name, "a");
    assert_eq!(parsed[1].name, "b");
}

#[test]
fn parse_volsync_falls_back_to_namespace_when_missing() {
    let path = write_temp(
        "nons",
        "\
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app }
spec: { restic: { repository: r } }
",
    );
    let parsed = parse_volsync(&[path], "the-fallback").unwrap();
    assert_eq!(parsed[0].namespace, "the-fallback");
}

#[test]
fn parse_volsync_reports_malformed_document() {
    let path = write_temp("bad", "this: : : not yaml\n  - [");
    let err = parse_volsync(&[path], "ns").unwrap_err();
    assert!(err.to_string().contains("not valid YAML/JSON"), "{err}");
}

#[test]
fn parse_secrets_folds_stringdata_into_data() {
    let path = write_temp(
        "stringdata",
        "\
apiVersion: v1
kind: Secret
metadata: { name: vs-kopia, namespace: media }
stringData:
  KOPIA_REPOSITORY: s3://bucket/app
  KOPIA_PASSWORD: hunter2
",
    );
    let map = parse_secrets(&[path], "fallback").unwrap();
    let secret = map
        .get(&("media".to_string(), "vs-kopia".to_string()))
        .expect("secret keyed by ns/name");
    let data = secret.data.as_ref().expect("stringData folded into data");
    assert_eq!(
        String::from_utf8(data["KOPIA_REPOSITORY"].0.clone()).unwrap(),
        "s3://bucket/app"
    );
    assert_eq!(
        String::from_utf8(data["KOPIA_PASSWORD"].0.clone()).unwrap(),
        "hunter2"
    );
    assert!(secret.string_data.is_none());
}

#[tokio::test]
async fn write_files_refuses_overwrite_without_force() {
    let dir = std::env::temp_dir().join("kopiur-io-test-overwrite");
    let _ = std::fs::remove_dir_all(&dir);
    let files = vec![("app.yaml".to_string(), "first".to_string())];
    write_files(&dir, &files, false).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("app.yaml")).unwrap(),
        "first"
    );

    // Second write without --force must refuse and leave the file intact.
    let files2 = vec![("app.yaml".to_string(), "second".to_string())];
    let err = write_files(&dir, &files2, false).await.unwrap_err();
    assert!(err.to_string().contains("already contains"), "{err}");
    assert_eq!(
        std::fs::read_to_string(dir.join("app.yaml")).unwrap(),
        "first"
    );

    // With --force it overwrites, and leaves no .part behind.
    write_files(&dir, &files2, true).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("app.yaml")).unwrap(),
        "second"
    );
    assert!(!dir.join("app.yaml.part").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
