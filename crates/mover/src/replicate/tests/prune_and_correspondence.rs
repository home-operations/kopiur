//! The correspondence set and the destination prune selections: retention
//! buckets, pins, and mirror-source vanished pairs.

use super::*;

// --- correspondence_set ------------------------------------------------------

#[test]
fn correspondence_covers_only_selected_source_present_dest_manifests() {
    let source = three_entries();
    let selected = select_identities(&[matcher(None, Some("prod"), None)], &[], &source);
    let dest = vec![
        // Selected + present in source ⇒ in the set, with s1's source id.
        entry(
            "d1",
            "mydb",
            "prod",
            "/pvc/mydb",
            "2026-08-01T02:00:00Z",
            "2026-08-01T02:05:00Z",
        ),
        // Selected identity but a startTime the source does not have (e.g. a
        // direct backup into the dest) ⇒ NOT a copy, never a copy CR.
        entry(
            "d2",
            "mydb",
            "prod",
            "/pvc/mydb",
            "2027-01-01T00:00:00Z",
            "2027-01-01T00:05:00Z",
        ),
        // Unselected identity ⇒ ignored.
        entry(
            "d3",
            "mydb",
            "staging",
            "/pvc/mydb",
            "2026-08-01T04:00:00Z",
            "2026-08-01T04:05:00Z",
        ),
    ];
    let set = correspondence_set(&source, &selected, &dest);
    assert_eq!(set.len(), 1);
    assert_eq!(set[0].dest_entry.id, "d1");
    assert_eq!(set[0].source_manifest_id, "s1");
}

// --- prune selections --------------------------------------------------------

fn row(name: &str, identity: IdentityTriple, start: &str, end: &str, pinned: bool) -> CopyRow {
    CopyRow {
        name: name.into(),
        snapshot_id: format!("id-{name}"),
        identity,
        start_time: Some(ts(start)),
        end_time: Some(ts(end)),
        pinned,
        unreadable: 0,
    }
}

#[test]
fn retention_prunes_per_identity_buckets_independently() {
    // keepLatest: 1 with TWO identities must keep one EACH (per-identity
    // bucketing), never one overall.
    let a = t("a", "h", "/pa");
    let b = t("b", "h", "/pb");
    let rows = vec![
        row(
            "a-new",
            a.clone(),
            "2026-08-02T00:00:00Z",
            "2026-08-02T00:05:00Z",
            false,
        ),
        row(
            "a-old",
            a.clone(),
            "2026-08-01T00:00:00Z",
            "2026-08-01T00:05:00Z",
            false,
        ),
        row(
            "b-new",
            b.clone(),
            "2026-08-02T01:00:00Z",
            "2026-08-02T01:05:00Z",
            false,
        ),
        row(
            "b-old",
            b.clone(),
            "2026-08-01T01:00:00Z",
            "2026-08-01T01:05:00Z",
            false,
        ),
    ];
    let retention: Retention =
        serde_json::from_value(serde_json::json!({ "keepLatest": 1 })).unwrap();
    let delete = retention_prune_names(&rows, &retention);
    assert_eq!(delete, vec!["a-old", "b-old"]);
}

#[test]
fn retention_exempts_pinned_and_keeps_rows_without_end_time() {
    let a = t("a", "h", "/pa");
    let mut no_end = row(
        "a-no-end",
        a.clone(),
        "2026-07-01T00:00:00Z",
        "2026-07-01T00:05:00Z",
        false,
    );
    no_end.end_time = None;
    let rows = vec![
        row(
            "a-new",
            a.clone(),
            "2026-08-02T00:00:00Z",
            "2026-08-02T00:05:00Z",
            false,
        ),
        row(
            "a-pinned",
            a.clone(),
            "2026-08-01T00:00:00Z",
            "2026-08-01T00:05:00Z",
            true,
        ),
        row(
            "a-old",
            a.clone(),
            "2026-07-31T00:00:00Z",
            "2026-07-31T00:05:00Z",
            false,
        ),
        no_end,
    ];
    let retention: Retention =
        serde_json::from_value(serde_json::json!({ "keepLatest": 1 })).unwrap();
    let delete = retention_prune_names(&rows, &retention);
    // Pinned exempt; missing end_time conservatively kept; only a-old goes.
    assert_eq!(delete, vec!["a-old"]);
}

#[test]
fn mirror_source_prunes_exactly_the_vanished_pairs() {
    let a = t("a", "h", "/pa");
    let source_keys = BTreeSet::from([(a.clone(), ts("2026-08-02T00:00:00Z"))]);
    let mut no_start = row(
        "a-no-start",
        a.clone(),
        "2026-08-01T00:00:00Z",
        "2026-08-01T00:05:00Z",
        false,
    );
    no_start.start_time = None;
    let rows = vec![
        // Still on the source ⇒ kept.
        row(
            "a-live",
            a.clone(),
            "2026-08-02T00:00:00Z",
            "2026-08-02T00:05:00Z",
            false,
        ),
        // Vanished from the source ⇒ pruned.
        row(
            "a-gone",
            a.clone(),
            "2026-08-01T00:00:00Z",
            "2026-08-01T00:05:00Z",
            false,
        ),
        // Vanished but pinned ⇒ exempt.
        row(
            "a-gone-pinned",
            a.clone(),
            "2026-07-01T00:00:00Z",
            "2026-07-01T00:05:00Z",
            true,
        ),
        // No parseable startTime ⇒ conservatively kept.
        no_start,
    ];
    let delete = mirror_prune_names(&rows, &source_keys);
    assert_eq!(delete, vec!["a-gone"]);
}
