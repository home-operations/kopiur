use super::*;
use std::collections::BTreeMap;
use tokio::io::AsyncWriteExt;

/// A fake transport: a map of dir-oid → manifest and file-oid → bytes.
struct FakeAccess {
    root: String,
    dirs: BTreeMap<String, DirManifest>,
    files: BTreeMap<String, Vec<u8>>,
}

impl SnapshotAccess for FakeAccess {
    type Error = OpsError;

    async fn snapshot_root(&mut self, _id: &str) -> Result<ObjectId, OpsError> {
        parse_oid(&self.root)
    }

    async fn list_dir(&mut self, oid: &ObjectId) -> Result<DirManifest, OpsError> {
        self.dirs
            .get(oid.as_str())
            .cloned()
            .ok_or_else(|| OpsError::UnexpectedKopiaOutput {
                what: format!("dir {}", oid.as_str()),
                detail: "fake: unknown dir oid".into(),
            })
    }

    async fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> Result<u64, OpsError> {
        let bytes = self.files.get(oid.as_str()).cloned().unwrap_or_default();
        sink.write_all(&bytes).await.unwrap();
        Ok(bytes.len() as u64)
    }
}

fn manifest(entries: serde_json::Value) -> DirManifest {
    serde_json::from_value(serde_json::json!({
        "stream": "kopia:directory",
        "entries": entries
    }))
    .unwrap()
}

/// root/
///   a.txt        (file, 16B)
///   sub/         (dir)
///     b.txt      (file, 11B)
fn fake() -> FakeAccess {
    let root = manifest(serde_json::json!([
        { "name": "a.txt", "type": "f", "obj": "kfile-a", "size": 16,
          "mtime": "2026-06-11T01:02:03.123456789Z" },
        { "name": "sub", "type": "d", "obj": "kdir-sub",
          "summ": { "size": 11, "files": 1, "dirs": 1 } }
    ]));
    let sub = manifest(serde_json::json!([
        { "name": "b.txt", "type": "f", "obj": "kfile-b", "size": 11 }
    ]));
    FakeAccess {
        root: "kroot".into(),
        dirs: BTreeMap::from([("kroot".to_string(), root), ("kdir-sub".to_string(), sub)]),
        files: BTreeMap::from([
            ("kfile-a".to_string(), b"hello kopiur e2e".to_vec()),
            ("kfile-b".to_string(), b"nested data".to_vec()),
        ]),
    }
}

fn oid(s: &str) -> ObjectId {
    parse_oid(s).expect("test oid")
}

#[test]
fn manifest_object_ids_from_real_repositories_pass_the_argv_gate() {
    // The gate fires on every id the walk follows, so a legitimate kopia id
    // that it rejected would break browsing outright. Dashes (entry-derived
    // ids), commas (section ids) and indirect ids must all pass; only a
    // flag-shaped or argv-hostile value is refused.
    for good in [
        "kfile-a",
        "kdir-sub",
        "kroot-other",
        "S12,34,kabc",
        "Ixdead",
    ] {
        assert_eq!(parse_oid(good).expect("valid oid").as_str(), good);
    }
    let err = parse_oid("--config-file=/x").unwrap_err();
    assert!(
        matches!(err, OpsError::UnexpectedKopiaOutput { .. }),
        "{err}"
    );
    assert!(err.to_string().contains("--config-file=/x"), "{err}");
}

#[test]
fn rel_path_validation_rejects_escapes_and_normalizes() {
    assert_eq!(validate_rel_path("").unwrap(), Vec::<String>::new());
    assert_eq!(validate_rel_path("a/b").unwrap(), vec!["a", "b"]);
    assert_eq!(validate_rel_path("./a//b/.").unwrap(), vec!["a", "b"]);
    assert!(matches!(
        validate_rel_path("/etc/passwd"),
        Err(OpsError::InvalidPath { .. })
    ));
    assert!(matches!(
        validate_rel_path("a/../b"),
        Err(OpsError::InvalidPath { .. })
    ));
}

#[tokio::test]
async fn walk_finds_nested_entries_and_reports_missing_paths() {
    let mut access = fake();
    let root = oid("kroot");
    // Root.
    let Walked::Root { oid } = walk(&mut access, &root, &[]).await.unwrap() else {
        panic!("empty path walks to the root");
    };
    assert_eq!(oid.as_str(), "kroot");
    // Nested file.
    let comps = validate_rel_path("sub/b.txt").unwrap();
    let Walked::Entry { path, entry } = walk(&mut access, &root, &comps).await.unwrap() else {
        panic!("expected an entry");
    };
    assert_eq!(path, "sub/b.txt");
    assert_eq!(entry.obj, "kfile-b");
    // Missing leaf and missing parent both name the walked path.
    let missing = validate_rel_path("sub/nope").unwrap();
    let err = walk(&mut access, &root, &missing).await.unwrap_err();
    assert!(matches!(err, OpsError::PathNotFound { ref path } if path == "sub/nope"));
    let missing = validate_rel_path("nope/deep").unwrap();
    let err = walk(&mut access, &root, &missing).await.unwrap_err();
    assert!(matches!(err, OpsError::PathNotFound { ref path } if path == "nope"));
    // Walking *through* a file is refused — with the NOT-a-directory
    // variant (the file IS a file; the problem is it isn't a directory).
    let through = validate_rel_path("a.txt/x").unwrap();
    assert!(matches!(
        walk(&mut access, &root, &through).await.unwrap_err(),
        OpsError::NotADirectory { .. }
    ));
}

#[tokio::test]
async fn walk_to_dir_lists_the_root_and_a_named_directory() {
    let mut access = fake();
    let root = oid("kroot");
    let (dir, manifest) = walk_to_dir(&mut access, &root, &[]).await.unwrap();
    assert_eq!(dir.as_str(), "kroot");
    assert_eq!(manifest.entries.len(), 2);
    let comps = validate_rel_path("sub").unwrap();
    let (dir, manifest) = walk_to_dir(&mut access, &root, &comps).await.unwrap();
    assert_eq!(dir.as_str(), "kdir-sub");
    assert_eq!(manifest.entries[0].name, "b.txt");
    // A file is refused with the entry type named.
    let comps = validate_rel_path("a.txt").unwrap();
    let err = walk_to_dir(&mut access, &root, &comps).await.unwrap_err();
    assert!(matches!(err, OpsError::NotADirectory { ref path, .. } if path == "a.txt"));
}

#[tokio::test]
async fn walk_to_file_refuses_directories_and_the_root() {
    let mut access = fake();
    let root = oid("kroot");
    let err = walk_to_file(&mut access, &root, &[], "").await.unwrap_err();
    assert!(matches!(err, OpsError::IsADirectory { .. }));
    let comps = validate_rel_path("sub").unwrap();
    let err = walk_to_file(&mut access, &root, &comps, "sub")
        .await
        .unwrap_err();
    assert!(matches!(err, OpsError::IsADirectory { ref path } if path == "sub"));
    // A regular file returns its validated oid and its entry.
    let comps = validate_rel_path("sub/b.txt").unwrap();
    let (oid, entry) = walk_to_file(&mut access, &root, &comps, "sub/b.txt")
        .await
        .unwrap();
    assert_eq!(oid.as_str(), "kfile-b");
    assert_eq!(entry.size, Some(11));
}

#[test]
fn snapshot_list_root_resolution_finds_the_id_or_says_its_gone() {
    let list = serde_json::json!([
        {
            "id": "kother",
            "source": { "host": "h", "userName": "u", "path": "/d" },
            "startTime": "2026-06-01T00:00:00Z",
            "endTime": "2026-06-01T00:00:01Z",
            "rootEntry": { "name": "d", "type": "d", "obj": "kroot-other" }
        },
        {
            "id": "kwanted",
            "source": { "host": "h", "userName": "u", "path": "/d" },
            "startTime": "2026-06-02T00:00:00Z",
            "endTime": "2026-06-02T00:00:01Z",
            "rootEntry": { "name": "d", "type": "d", "obj": "kroot-wanted" }
        }
    ]);
    let bytes = serde_json::to_vec(&list).unwrap();
    assert_eq!(
        root_oid_from_list(&bytes, "kwanted").unwrap().as_str(),
        "kroot-wanted"
    );
    assert!(matches!(
        root_oid_from_list(&bytes, "kgone").unwrap_err(),
        OpsError::SnapshotMissingInRepo { .. }
    ));
    assert!(matches!(
        root_oid_from_list(b"not json", "k").unwrap_err(),
        OpsError::UnexpectedKopiaOutput { .. }
    ));
}

#[test]
fn dir_manifest_parsing_checks_the_stream_marker() {
    let good = serde_json::to_vec(&serde_json::json!({
        "stream": "kopia:directory",
        "entries": [{ "name": "x", "type": "f", "obj": "k1", "size": 1 }]
    }))
    .unwrap();
    assert_eq!(
        parse_dir_manifest(&good, &oid("kdir"))
            .unwrap()
            .entries
            .len(),
        1
    );
    let wrong = serde_json::to_vec(&serde_json::json!({
        "stream": "kopia:other", "entries": []
    }))
    .unwrap();
    let msg = parse_dir_manifest(&wrong, &oid("kdir"))
        .unwrap_err()
        .to_string();
    assert!(msg.contains("kopia:other"), "{msg}");
}
