use super::*;

#[test]
fn entry_errors_parse_from_ignored_error_snapshot() {
    // The exact shape kopia 0.23.1 emits when ignore-file-errors is set: exit 0,
    // numFailed=0, but summ.errors[] still lists every skipped entry (verified
    // empirically against a uid-2000 0600 tree snapshotted as uid 65532).
    let json = r#"{
            "id": "k1",
            "source": {"host": "h", "userName": "u", "path": "/pvc"},
            "startTime": "2026-06-02T03:13:59Z",
            "endTime": "2026-06-02T03:14:00Z",
            "rootEntry": {
                "name": "pvc", "type": "d", "obj": "k1",
                "summ": {"size": 7, "files": 2, "dirs": 2, "numFailed": 0, "errors": [
                    {"path": "secret_dir", "error": "cannot create iterator: unable to read directory: open /pvc/secret_dir: permission denied"},
                    {"path": "topsecret.txt", "error": "unable to open file: open /pvc/topsecret.txt: permission denied"}
                ]}
            }
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    // numFailed is 0 (errors were ignored by policy) — so the COUNT must come from
    // entry_errors(), not error_count(), or the incomplete snapshot stays silent.
    assert_eq!(r.error_count(), 0);
    assert_eq!(r.entry_errors().len(), 2);
    assert_eq!(r.entry_errors()[0].path, "secret_dir");
    assert!(r.entry_errors()[1].error.contains("permission denied"));
}

#[test]
fn entry_errors_empty_on_clean_snapshot() {
    let json = r#"{
            "id": "k1", "source": {"host": "h", "userName": "u", "path": "/p"},
            "startTime": "2026-06-02T03:13:59Z", "endTime": "2026-06-02T03:14:00Z",
            "rootEntry": {"name": "p", "type": "d", "obj": "k1", "summ": {"size": 4096, "files": 12}}
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    assert!(r.entry_errors().is_empty());
}

#[test]
fn index_blob_list_counts_entries() {
    // The real shape emitted by `kopia index list --json` (verified against
    // kopia 0.23.0): a JSON array of entries. The count is the array length.
    let json = r#"[
            {"id":"xn0_aaa-c1","length":143,"timestamp":"2026-06-15T22:30:50.3-07:00","Superseded":null},
            {"id":"xn0_bbb-c1","length":201,"timestamp":"2026-06-15T22:31:01.1-07:00","Superseded":null}
        ]"#;
    let entries: Vec<IndexBlobEntry> = serde_json::from_str(json).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, "xn0_aaa-c1");
    assert_eq!(entries[1].length, 201);
}

#[test]
fn index_blob_list_empty_is_zero() {
    let entries: Vec<IndexBlobEntry> = serde_json::from_str("[]").unwrap();
    assert_eq!(entries.len(), 0);
}

#[test]
fn snapshot_source_identity() {
    let s = SnapshotSource {
        host: "h".into(),
        user_name: "u".into(),
        path: "/p".into(),
    };
    assert_eq!(s.identity(), "u@h:/p");
}

// --- DirManifest: the EXACT `kopia show <dir-oid>` JSON shape, verified
// against kopia 0.23. ---

#[test]
fn dir_manifest_parses_the_verified_kopia_show_shape() {
    let json = r#"{
            "stream": "kopia:directory",
            "entries": [
                {
                    "name": "sub",
                    "type": "d",
                    "mode": "0755",
                    "mtime": "2026-06-10T12:00:00Z",
                    "obj": "kdeadbeef",
                    "summ": {"size": 7, "files": 1, "dirs": 1, "maxTime": "2026-06-10T12:00:00Z"}
                },
                {
                    "name": "a.txt",
                    "type": "f",
                    "mode": "0644",
                    "size": 6,
                    "mtime": "2026-06-10T11:59:00Z",
                    "obj": "1f00dcafe"
                }
            ],
            "summary": {"size": 13, "files": 2, "dirs": 2}
        }"#;
    let m: DirManifest = serde_json::from_str(json).unwrap();
    assert_eq!(m.stream, "kopia:directory");
    assert_eq!(m.entries.len(), 2);

    // Directory entry: no top-level size, aggregate counters under summ.
    let dir = &m.entries[0];
    assert_eq!(dir.name, "sub");
    assert_eq!(dir.entry_type, "d");
    assert_eq!(dir.obj, "kdeadbeef");
    assert_eq!(dir.mode.as_deref(), Some("0755"));
    assert_eq!(dir.size, None);
    let summ = dir.summ.as_ref().expect("directory summ");
    assert_eq!(summ.size, Some(7));
    assert_eq!(summ.files, Some(1));
    assert_eq!(summ.dirs, Some(1));

    // File entry: top-level size, no summ.
    let file = &m.entries[1];
    assert_eq!(file.name, "a.txt");
    assert_eq!(file.entry_type, "f");
    assert_eq!(file.obj, "1f00dcafe");
    assert_eq!(file.size, Some(6));
    assert_eq!(file.mtime.as_deref(), Some("2026-06-10T11:59:00Z"));
    assert!(file.summ.is_none());
}

#[test]
fn dir_manifest_tolerates_missing_entries_and_unknown_fields() {
    // An empty directory manifest has no `entries`; future kopia fields
    // (and the unmapped top-level `summary`) must not fail the parse.
    let m: DirManifest =
        serde_json::from_str(r#"{"stream": "kopia:directory", "futureField": 1}"#).unwrap();
    assert_eq!(m.stream, "kopia:directory");
    assert!(m.entries.is_empty());
}

fn dir_entry(json: serde_json::Value) -> DirEntry {
    serde_json::from_value(json).expect("a DirEntry fixture must deserialize")
}

#[test]
fn entry_kind_maps_f_d_s_and_passes_other_through() {
    let kind = |t: &str| dir_entry(serde_json::json!({"name": "x", "type": t, "obj": "k1"})).kind();
    assert_eq!(kind("f"), EntryKind::File);
    assert_eq!(kind("d"), EntryKind::Dir);
    assert_eq!(kind("s"), EntryKind::Symlink);
    assert_eq!(kind("c"), EntryKind::Other("c".to_string()));
}

#[test]
fn display_size_falls_back_to_summ() {
    let file = dir_entry(serde_json::json!({"name": "a", "type": "f", "obj": "k1", "size": 7}));
    assert_eq!(file.display_size(), Some(7));
    let dir = dir_entry(serde_json::json!({
        "name": "d", "type": "d", "obj": "k2", "summ": {"size": 42, "files": 3}
    }));
    assert_eq!(dir.display_size(), Some(42));
    let bare = dir_entry(serde_json::json!({"name": "s", "type": "s", "obj": "k3"}));
    assert_eq!(bare.display_size(), None);
}
