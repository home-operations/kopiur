//! The discovered-catalog ConfigMap size (#237): slim entries and the
//! result size budget.

use super::*;

// --- issue #237: ConfigMap size (slim entries + size guard) ---

/// A realistic full-size list entry: a populated `rootEntry.summ` with an
/// unbounded per-file `errors` list, a `retentionReason` array, and a
/// `description` — the bloat that pushed real repositories past the 1 MiB
/// ConfigMap limit at ~500 entries.
fn fat_entry(id: &str) -> SnapshotListEntry {
    let now = chrono::Utc::now();
    let errors: Vec<kopiur_kopia::EntryError> = (0..20)
        .map(|i| kopiur_kopia::EntryError {
            path: format!("var/lib/app/data/subdir-{i}/some-long-filename-{i}.dat"),
            error: format!("error reading {i}: permission denied (os error 13)"),
        })
        .collect();
    SnapshotListEntry {
        id: id.into(),
        source: kopiur_kopia::SnapshotSource {
            user_name: "app-config".into(),
            host: "some-namespace".into(),
            path: "/pvc/app-config".into(),
        },
        description: "a fairly wordy free-form snapshot description that nobody reads".into(),
        start_time: now - chrono::Duration::seconds(60),
        end_time: now,
        stats: kopiur_kopia::SnapshotStats {
            total_size: 4096,
            ..Default::default()
        },
        root_entry: Some(kopiur_kopia::RootEntry {
            name: "app-config".into(),
            entry_type: "d".into(),
            obj: "kdeadbeefdeadbeefdeadbeef".into(),
            summary: Some(kopiur_kopia::DirSummary {
                size: 4096,
                files: 12,
                symlinks: 0,
                dirs: 3,
                max_time: None,
                num_failed: 20,
                errors,
                incomplete: None,
            }),
        }),
        retention_reason: vec!["latest-1".into(), "daily-1".into(), "weekly-1".into()],
        // Raw manifest tags: the reserved config tag, the kopiur-meta
        // payload, and an unbounded user tag — only the meta may survive.
        tags: BTreeMap::from([
            ("tag:kopiur".to_string(), "config:nightly".to_string()),
            (
                "tag:kopiur-meta".to_string(),
                r#"{"schema":1,"src":"explicit","uid":3001,"extra":true}"#.to_string(),
            ),
            ("tag:team".to_string(), "x".repeat(4096)),
        ]),
        incomplete: None,
    }
}

#[test]
fn slim_catalog_entry_drops_heavy_fields_keeps_consumed_ones() {
    let slim = slim_catalog_entry(fat_entry("k1"));
    // Dropped (never read by the controller).
    assert!(slim.root_entry.is_none());
    assert!(slim.retention_reason.is_empty());
    // Preserved (the catalog reads exactly these).
    assert_eq!(slim.id, "k1");
    assert_eq!(
        slim.source.identity(),
        "app-config@some-namespace:/pvc/app-config"
    );
    assert_eq!(slim.stats.total_size, 4096);
    // The description rides CAPPED (the catalog copies it onto the CR).
    assert_eq!(
        slim.description,
        "a fairly wordy free-form snapshot description that nobody reads"
    );
    // Tags are normalized: ONLY the canonical kopiur-meta payload survives —
    // raw user tags and the legacy config tag never ride the wire.
    assert_eq!(slim.tags.len(), 1, "{:?}", slim.tags);
    assert_eq!(
        slim.tags.get(KOPIUR_META_TAG).map(String::as_str),
        Some(r#"{"schema":1,"src":"explicit","uid":3001}"#),
        "canonical re-encode (unknown extras dropped, key bare)"
    );
}

#[test]
fn slim_catalog_entry_caps_a_foreign_sized_description() {
    let mut e = fat_entry("k1");
    e.description = "é".repeat(DESCRIPTION_WIRE_CAP_BYTES); // 2 bytes/char
    let slim = slim_catalog_entry(e);
    assert!(slim.description.len() <= DESCRIPTION_WIRE_CAP_BYTES);
    assert!(slim.description.is_char_boundary(slim.description.len()));
}

#[test]
fn normalize_meta_tags_keeps_undecodable_values_bounded_verbatim() {
    // A newer schema must reach the controller intact so it classifies
    // UnsupportedSchema (and counts it) — normalization must not eat it.
    let newer = BTreeMap::from([(
        "tag:kopiur-meta".to_string(),
        r#"{"schema":2,"src":"quantum","qbit":1}"#.to_string(),
    )]);
    let out = normalize_meta_tags(&newer);
    assert_eq!(
        out.get(KOPIUR_META_TAG).map(String::as_str),
        Some(r#"{"schema":2,"src":"quantum","qbit":1}"#)
    );
    assert!(matches!(
        decode_meta_tag(&out),
        MetaTagDecode::UnsupportedSchema { schema: 2 }
    ));

    // A forged multi-MB malformed value is truncated to the wire cap.
    let forged = BTreeMap::from([(
        "tag:kopiur-meta".to_string(),
        format!("{{{}", "x".repeat(1_000_000)),
    )]);
    let out = normalize_meta_tags(&forged);
    assert!(out.get(KOPIUR_META_TAG).unwrap().len() <= META_TAG_WIRE_CAP_BYTES);
    assert!(matches!(
        decode_meta_tag(&out),
        MetaTagDecode::Malformed { .. }
    ));

    // No meta at all → an EMPTY map (no `kopiur-meta` key minted from nothing).
    let none = BTreeMap::from([("tag:team".to_string(), "billing".to_string())]);
    assert!(normalize_meta_tags(&none).is_empty());
}

#[test]
fn prepare_catalog_entries_returns_slimmed_entries() {
    let listing = vec![fat_entry("a"), fat_entry("b")];
    let PreparedCatalog {
        entries: kept,
        truncated,
        ..
    } = prepare_catalog_entries(listing, None, MAX_RETURNED_SNAPSHOTS, 1);
    assert!(!truncated);
    assert!(
        kept.iter()
            .all(|e| e.root_entry.is_none() && e.retention_reason.is_empty()),
        "returned entries must be slimmed"
    );
}

#[test]
fn full_catalog_of_fat_entries_fits_under_the_configmap_limit_once_slimmed() {
    const K8S_CONFIGMAP_LIMIT: usize = 1_048_576;
    let raw: Vec<SnapshotListEntry> = (0..MAX_RETURNED_SNAPSHOTS)
        .map(|i| fat_entry(&format!("k{i}")))
        .collect();

    // Without slimming, a full cap's worth of real entries blows past 1 MiB —
    // this is the bug: the count cap is not a size cap.
    let unslimmed = BootstrapResult::ready(
        false,
        Some("u".into()),
        Some(raw.len() as i64),
        raw.clone(),
        false,
        0,
        Some(1),
    );
    assert!(
        serde_json::to_string(&unslimmed).unwrap().len() > K8S_CONFIGMAP_LIMIT,
        "the test fixture must actually exceed the limit unslimmed, else it proves nothing"
    );

    // Slimmed via the real prepare path, the same 1000 entries fit comfortably.
    let slim = prepare_catalog_entries(raw, None, MAX_RETURNED_SNAPSHOTS, 1).entries;
    let result = BootstrapResult::ready(
        false,
        Some("u".into()),
        Some(slim.len() as i64),
        slim,
        false,
        0,
        Some(1),
    );
    let size = serde_json::to_string(&result).unwrap().len();
    assert!(
        size < RESULT_SIZE_BUDGET_BYTES,
        "slimmed 1000-entry result must fit the budget, was {size} bytes"
    );
}

#[test]
fn enforce_result_size_budget_trims_over_budget_and_flags_truncated() {
    let slim: Vec<SnapshotListEntry> = (0..200)
        .map(|i| slim_catalog_entry(fat_entry(&format!("k{i}"))))
        .collect();
    let result =
        BootstrapResult::ready(false, Some("u".into()), Some(200), slim, false, 0, Some(1));
    // A deliberately tiny budget forces trimming.
    let guarded = enforce_result_size_budget(result, 4_096);
    assert!(guarded.snapshots.len() < 200, "must have dropped entries");
    assert!(guarded.snapshots_truncated, "must flag the truncation");
    // The authoritative count is never rewritten by the size guard.
    assert_eq!(guarded.snapshot_count, Some(200));
    assert!(
        serde_json::to_string(&guarded).unwrap().len() <= 4_096 || guarded.snapshots.is_empty(),
        "trims until it fits (or nothing is left to drop)"
    );
}

#[test]
fn enforce_result_size_budget_is_a_noop_under_budget() {
    let slim = vec![slim_catalog_entry(fat_entry("k1"))];
    let result = BootstrapResult::ready(false, Some("u".into()), Some(1), slim, false, 0, Some(1));
    let before = result.clone();
    let guarded = enforce_result_size_budget(result, RESULT_SIZE_BUDGET_BYTES);
    assert_eq!(
        guarded, before,
        "an in-budget result must be left untouched"
    );
}
