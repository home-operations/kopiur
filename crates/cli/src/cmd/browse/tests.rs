use super::*;
use std::collections::BTreeMap;

/// A fake transport: a map of dir-oid → manifest and file-oid → bytes.
/// The shared walk is tested against `kopiur_ops`' own fake; this one
/// carries the CLI's error type, so the REPL and the download path (which
/// raise CLI-only failures) are testable without a cluster.
struct FakeAccess {
    root: String,
    dirs: BTreeMap<String, DirManifest>,
    files: BTreeMap<String, Vec<u8>>,
}

impl SnapshotAccess for FakeAccess {
    type Error = CliError;

    async fn snapshot_root(&mut self, _id: &str) -> Result<ObjectId, CliError> {
        Ok(parse_oid(&self.root)?)
    }

    async fn list_dir(&mut self, oid: &ObjectId) -> Result<DirManifest, CliError> {
        self.dirs.get(oid.as_str()).cloned().ok_or_else(|| {
            OpsError::UnexpectedKopiaOutput {
                what: format!("dir {}", oid.as_str()),
                detail: "fake: unknown dir oid".into(),
            }
            .into()
        })
    }

    async fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> Result<u64, CliError> {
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

fn oid(s: &str) -> ObjectId {
    parse_oid(s).expect("test oid")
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

#[test]
fn ls_table_renders_name_type_size_modified_and_wide_adds_object() {
    let m = fake().dirs["kroot"].clone();
    let table = render_manifest(&m, OutputFormat::Table).unwrap();
    let lines: Vec<&str> = table.lines().collect();
    assert!(lines[0].starts_with("NAME"), "{table}");
    assert!(
        lines[0].contains("TYPE") && lines[0].contains("SIZE"),
        "{table}"
    );
    assert!(lines[0].contains("MODIFIED") && !lines[0].contains("OBJECT"));
    let a = lines.iter().find(|l| l.starts_with("a.txt")).unwrap();
    assert!(a.contains("file") && a.contains("16 B"), "{a}");
    // mtime trimmed to seconds.
    assert!(a.contains("2026-06-11 01:02:03"), "{a}");
    // Directory row: trailing slash, aggregate size from summ.
    let sub = lines.iter().find(|l| l.starts_with("sub/")).unwrap();
    assert!(sub.contains("dir") && sub.contains("11 B"), "{sub}");

    let wide = render_manifest(&m, OutputFormat::Wide).unwrap();
    assert!(wide.lines().next().unwrap().contains("OBJECT"), "{wide}");
    assert!(
        wide.contains("kfile-a") && wide.contains("kdir-sub"),
        "{wide}"
    );
}

#[test]
fn ls_json_emits_the_manifest_verbatim_and_name_lists_names() {
    let m = fake().dirs["kroot"].clone();
    let json = render_manifest(&m, OutputFormat::Json).unwrap();
    let parsed: DirManifest = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, m, "-o json is the manifest verbatim");
    let names = render_manifest(&m, OutputFormat::Name).unwrap();
    assert_eq!(names, "a.txt\nsub/\n");
    // Empty dir table output is honest, not a bare header.
    let empty = manifest(serde_json::json!([]));
    assert_eq!(
        render_manifest(&empty, OutputFormat::Table).unwrap(),
        "(empty directory)\n"
    );
}

#[tokio::test]
async fn repl_navigates_lists_and_reads() {
    let mut access = fake();
    let mut state = ReplState::new(oid("kroot"));
    let mut sink: Vec<u8> = Vec::new();

    // pwd at root.
    let mut out = String::new();
    state
        .step(&mut access, "pwd", &mut out, &mut sink)
        .await
        .unwrap();
    assert_eq!(out, "/\n");

    // cd into sub, pwd reflects it, ls shows b.txt.
    let mut out = String::new();
    state
        .step(&mut access, "cd sub", &mut out, &mut sink)
        .await
        .unwrap();
    state
        .step(&mut access, "pwd", &mut out, &mut sink)
        .await
        .unwrap();
    assert!(out.contains("/sub"), "{out}");
    let mut out = String::new();
    state
        .step(&mut access, "ls", &mut out, &mut sink)
        .await
        .unwrap();
    assert!(out.contains("b.txt"), "{out}");

    // cat is REPL-relative and streams to the sink.
    state
        .step(&mut access, "cat b.txt", &mut String::new(), &mut sink)
        .await
        .unwrap();
    assert_eq!(sink, b"nested data");

    // cd .. pops; popping at the root stays at the root.
    let mut out = String::new();
    state
        .step(&mut access, "cd ..", &mut out, &mut sink)
        .await
        .unwrap();
    assert_eq!(state.pwd(), "/");
    state
        .step(&mut access, "cd ..", &mut out, &mut sink)
        .await
        .unwrap();
    assert_eq!(state.pwd(), "/", "the REPL can never climb above the root");

    // A bad path errors WITHOUT quitting (the loop prints and continues).
    let err = state
        .step(&mut access, "cat nope.txt", &mut String::new(), &mut sink)
        .await
        .unwrap_err();
    assert!(matches!(err, CliError::Ops(OpsError::PathNotFound { .. })));

    // quit / unknown commands.
    let mut out = String::new();
    assert!(matches!(
        state
            .step(&mut access, "frobnicate", &mut out, &mut sink)
            .await
            .unwrap(),
        ReplOutcome::Continue
    ));
    assert!(out.contains("unknown command"), "{out}");
    assert!(matches!(
        state
            .step(&mut access, "quit", &mut out, &mut sink)
            .await
            .unwrap(),
        ReplOutcome::Quit
    ));
}

#[tokio::test]
async fn download_verifies_the_byte_count_and_removes_partials() {
    let mut access = fake();
    // Lie about the size: the manifest says 999, the stream yields 16.
    let entry: DirEntry = serde_json::from_value(serde_json::json!({
        "name": "a.txt", "type": "f", "obj": "kfile-a", "size": 999
    }))
    .unwrap();
    let dest = std::env::temp_dir().join(format!("kopiur-dl-test-{}-a.txt", std::process::id()));
    let err = download_to_file(&mut access, &oid("kfile-a"), &entry, "a.txt", &dest)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CliError::DownloadIncomplete {
                expected: 999,
                actual: 16,
                ..
            }
        ),
        "{err}"
    );
    assert!(!dest.exists(), "the partial file must be removed");

    // Honest size: the file lands with the right bytes.
    let entry: DirEntry = serde_json::from_value(serde_json::json!({
        "name": "a.txt", "type": "f", "obj": "kfile-a", "size": 16
    }))
    .unwrap();
    let n = download_to_file(&mut access, &oid("kfile-a"), &entry, "a.txt", &dest)
        .await
        .unwrap();
    assert_eq!(n, 16);
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello kopiur e2e");
    let _ = std::fs::remove_file(&dest);
}
