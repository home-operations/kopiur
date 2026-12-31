//! `expected_keys` / `missing_after_migrate`: which pairs a migrate must
//! have produced, and how the missing sample is rendered.

use super::*;

// --- expected_keys / missing_after_migrate -----------------------------------

#[test]
fn missing_after_migrate_reports_only_absent_expected_pairs() {
    let source = three_entries();
    let selected = select_identities(&[], &[], &source);
    // Destination holds s1's pair (under a NEW dest manifest id — the id is
    // irrelevant, the key is (identity, startTime)) but not s2's / s3's.
    let dest = vec![entry(
        "d1",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-08-01T02:00:00Z",
        "2026-08-01T02:05:00Z",
    )];
    let missing = missing_after_migrate(&source, &selected, &dest, false);
    assert_eq!(missing.len(), 2);
    assert!(missing.contains(&(
        t("otherdb", "prod", "/pvc/otherdb"),
        ts("2026-08-01T03:00:00Z")
    )));
    assert!(missing.contains(&(
        t("mydb", "staging", "/pvc/mydb"),
        ts("2026-08-01T04:00:00Z")
    )));

    // Everything present ⇒ nothing missing.
    let dest_full: Vec<_> = source
        .iter()
        .enumerate()
        .map(|(i, e)| {
            entry(
                &format!("d{i}"),
                &e.source.user_name,
                &e.source.host,
                &e.source.path,
                &e.start_time.to_rfc3339(),
                &e.end_time.to_rfc3339(),
            )
        })
        .collect();
    assert!(missing_after_migrate(&source, &selected, &dest_full, false).is_empty());
}

#[test]
fn latest_only_expects_only_the_newest_snapshot_per_identity() {
    let source = vec![
        entry(
            "old",
            "mydb",
            "prod",
            "/pvc/mydb",
            "2026-08-01T02:00:00Z",
            "2026-08-01T02:05:00Z",
        ),
        entry(
            "new",
            "mydb",
            "prod",
            "/pvc/mydb",
            "2026-08-02T02:00:00Z",
            "2026-08-02T02:05:00Z",
        ),
    ];
    let selected = select_identities(&[], &[], &source);
    let expected = expected_keys(&source, &selected, true);
    assert_eq!(
        expected,
        BTreeSet::from([(t("mydb", "prod", "/pvc/mydb"), ts("2026-08-02T02:00:00Z"))])
    );
    // A destination holding only the newest is complete under latest-only…
    let dest = vec![entry(
        "d",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-08-02T02:00:00Z",
        "2026-08-02T02:05:00Z",
    )];
    assert!(missing_after_migrate(&source, &selected, &dest, true).is_empty());
    // …but incomplete under full-history.
    assert_eq!(
        missing_after_migrate(&source, &selected, &dest, false).len(),
        1
    );
}

#[test]
fn unselected_identities_never_count_as_expected_or_present() {
    let source = three_entries();
    let selected = select_identities(&[matcher(Some("mydb"), Some("prod"), None)], &[], &source);
    // A dest holding ONLY an unselected identity contributes nothing.
    let dest = vec![entry(
        "d2",
        "otherdb",
        "prod",
        "/pvc/otherdb",
        "2026-08-01T03:00:00Z",
        "2026-08-01T03:05:00Z",
    )];
    let missing = missing_after_migrate(&source, &selected, &dest, false);
    assert_eq!(
        missing,
        vec![(t("mydb", "prod", "/pvc/mydb"), ts("2026-08-01T02:00:00Z"))]
    );
}

#[test]
fn missing_sample_caps_and_renders_identity_at_start_time() {
    let missing: Vec<SnapKey> = (0..15)
        .map(|i| (t("u", "h", &format!("/p{i}")), ts("2026-08-01T02:00:00Z")))
        .collect();
    let sample = missing_sample(&missing, 10);
    assert_eq!(sample.matches("u@h:").count(), 10, "capped at 10: {sample}");
    assert!(
        sample.contains("u@h:/p0@2026-08-01T02:00:00+00:00"),
        "{sample}"
    );
}

// --- damaged_copies ----------------------------------------------------------

/// kopia saves a copy although it could not read every file, so it passes the
/// post-verify.
#[test]
fn a_copy_with_unreadable_files_is_damaged() {
    let source = three_entries();
    let selected = select_identities(&[], &[], &source);
    let mut dest = three_entries();
    assert!(damaged_copies(&source, &selected, &dest).is_empty());
    dest[1].stats.error_count = 3;
    dest[2].stats.ignored_error_count = 1;
    let ids = |d: Vec<&SnapshotListEntry>| d.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(damaged_copies(&source, &selected, &dest)), ["s2", "s3"]);
    assert!(missing_after_migrate(&source, &selected, &dest, false).is_empty());

    // A source backup that skipped more files says nothing about the copy, which
    // failed to read ones the source does have.
    let mut partial_source = source.clone();
    partial_source[1].stats.error_count = 5;
    assert_eq!(
        ids(damaged_copies(&partial_source, &selected, &dest)),
        ["s2", "s3"]
    );
    // Unless it IS the source's manifest, copied blob by blob.
    let root: kopiur_kopia::RootEntry =
        serde_json::from_value(serde_json::json!({ "obj": "k1" })).unwrap();
    partial_source[1].root_entry = Some(root.clone());
    dest[1].root_entry = Some(root);
    assert_eq!(
        ids(damaged_copies(&partial_source, &selected, &dest)),
        ["s3"]
    );

    // The destination's own backups are not copies.
    let other = select_identities(&[matcher(None, Some("staging"), None)], &[], &source);
    assert_eq!(ids(damaged_copies(&source, &other, &dest)), ["s3"]);
}
