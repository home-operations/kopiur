use super::*;

// --- recorded_from_entry / backfill_patch / entry_description -----------

fn meta_entry(id: &str, tag_key: &str, value: &str) -> SnapshotListEntry {
    let mut e = entry(id, ("u", "h", "/p"), t(10));
    e.tags.insert(tag_key.to_string(), value.to_string());
    e
}

fn cr_with(id: &str, recorded: bool, description: Option<&str>) -> Snapshot {
    use kopiur_api::snapshot::{SnapshotInfo, SnapshotStatus};
    let mut s = Snapshot::new(
        "row",
        serde_json::from_value(serde_json::json!({})).unwrap(),
    );
    s.metadata.namespace = Some("ns".into());
    s.status = Some(SnapshotStatus {
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: id.to_string(),
            identity: kopiur_api::common::ResolvedIdentity {
                username: "u".into(),
                hostname: "h".into(),
                source_path: Some("/p".into()),
            },
            description: description.map(String::from),
        }),
        recorded: recorded.then_some(kopiur_api::RecordedSnapshotMeta {
            schema: 1,
            src: kopiur_api::RecordedSrc::Explicit,
            uid: Some(1),
            gid: None,
            fs_group: None,
        }),
        ..Default::default()
    });
    s
}

const VALID_META: &str = r#"{"schema":1,"src":"inherited","uid":1000}"#;

#[test]
fn recorded_from_entry_accepts_both_wire_key_shapes() {
    use kopiur_api::MetaTagDecode;
    // In-process listing: raw manifest key.
    let raw = meta_entry("a", "tag:kopiur-meta", VALID_META);
    assert!(matches!(
        recorded_from_entry(&raw),
        MetaTagDecode::Decoded(m) if m.uid == Some(1000)
    ));
    // Bootstrap-result wire: mover-normalized bare key.
    let normalized = meta_entry("a", "kopiur-meta", VALID_META);
    assert!(matches!(
        recorded_from_entry(&normalized),
        MetaTagDecode::Decoded(m) if m.uid == Some(1000)
    ));
    assert!(matches!(
        recorded_from_entry(&entry("a", ("u", "h", "/p"), t(10))),
        MetaTagDecode::Absent
    ));
}

#[test]
fn backfill_patch_adds_recorded_only_while_absent() {
    let e = meta_entry("a", "tag:kopiur-meta", VALID_META);
    // Absent → a targeted patch carrying exactly `recorded`.
    let patch = backfill_patch(&e, &cr_with("a", false, None)).expect("patch planned");
    assert_eq!(patch["recorded"]["uid"], 1000);
    assert_eq!(patch["recorded"]["src"], "inherited");
    assert!(
        patch.get("conditions").is_none() && patch.get("phase").is_none(),
        "the backfill must touch ONLY recorded/description: {patch}"
    );
    // Already recorded → idempotent no-op (no churn).
    assert!(backfill_patch(&e, &cr_with("a", true, None)).is_none());
    // Id mismatch → never patch someone else's row.
    assert!(backfill_patch(&e, &cr_with("other", false, None)).is_none());
    // Malformed tag → degrade to no patch (counted by the scan, not here).
    let bad = meta_entry("a", "kopiur-meta", "not json");
    assert!(backfill_patch(&bad, &cr_with("a", false, None)).is_none());
}

#[test]
fn backfill_patch_adds_description_only_when_cr_lacks_one() {
    let mut e = meta_entry("a", "kopiur-meta", VALID_META);
    e.description = "from the repository".to_string();
    let patch = backfill_patch(&e, &cr_with("a", false, None)).unwrap();
    assert_eq!(patch["snapshot"]["description"], "from the repository");
    // CR already carries a description → leave it alone.
    let patch = backfill_patch(&e, &cr_with("a", false, Some("existing"))).unwrap();
    assert!(patch.get("snapshot").is_none(), "{patch}");
}

#[test]
fn entry_description_is_capped_char_boundary_safe() {
    let mut e = entry("a", ("u", "h", "/p"), t(10));
    assert_eq!(entry_description(&e), None, "empty stays absent");
    e.description = "short".into();
    assert_eq!(entry_description(&e).as_deref(), Some("short"));
    // A foreign-writer-sized description is capped at DESCRIPTION_CAP_BYTES.
    e.description = "é".repeat(DESCRIPTION_CAP_BYTES); // 2 bytes per char
    let capped = entry_description(&e).unwrap();
    assert!(capped.len() <= DESCRIPTION_CAP_BYTES);
    assert!(capped.is_char_boundary(capped.len()));
    assert_eq!(
        capped.len(),
        DESCRIPTION_CAP_BYTES,
        "even split backs off safely"
    );
}
