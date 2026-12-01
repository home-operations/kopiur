//! `apply_foreign_prefilter` / `prepare_catalog_entries`: foreign-cluster
//! entries are dropped before the cap counts.

use super::*;

// --- apply_foreign_prefilter / prepare_catalog_entries ---

fn entry(id: &str, host: &str) -> SnapshotListEntry {
    let now = chrono::Utc::now();
    SnapshotListEntry {
        id: id.into(),
        source: kopiur_kopia::SnapshotSource {
            user_name: "u".into(),
            host: host.into(),
            path: "/p".into(),
        },
        description: String::new(),
        start_time: now - chrono::Duration::seconds(60),
        end_time: now,
        stats: kopiur_kopia::SnapshotStats::default(),
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

#[test]
fn foreign_prefilter_drops_only_foreign_cluster_suffixed_entries() {
    let listing = vec![
        entry("a", "billing.east"),
        entry("b", "billing.west"),
        entry("c", "checkout"),
    ];
    let (kept, dropped) = apply_foreign_prefilter(listing, Some("east"));
    let kept_hosts: Vec<&str> = kept.iter().map(|e| e.source.host.as_str()).collect();
    assert_eq!(kept_hosts, vec!["billing.east", "checkout"]);
    assert_eq!(dropped, 1);
}

#[test]
fn foreign_prefilter_none_drops_nothing() {
    // Would classify ForeignCluster if the prefilter were armed — but it isn't.
    let listing = vec![entry("a", "billing.west")];
    let (kept, dropped) = apply_foreign_prefilter(listing, None);
    assert_eq!(kept.len(), 1);
    assert_eq!(dropped, 0);
}

#[test]
fn cap_applies_after_the_foreign_prefilter_so_dropped_entries_dont_count() {
    // 1000 own entries + 50 foreign ones = 1050 raw, which WOULD trip the cap if
    // it ran first — the prefilter drops the 50 foreign ones BEFORE the cap, so
    // all 1000 own entries come back untruncated.
    let mut listing: Vec<SnapshotListEntry> = (0..1000)
        .map(|i| entry(&format!("own-{i}"), "checkout"))
        .collect();
    listing.extend((0..50).map(|i| entry(&format!("foreign-{i}"), "billing.west")));
    let PreparedCatalog {
        entries: kept,
        truncated,
        foreign_suffix_dropped: dropped,
        ..
    } = prepare_catalog_entries(listing, Some("east"), MAX_RETURNED_SNAPSHOTS, 1);
    assert_eq!(dropped, 50);
    assert!(
        !truncated,
        "the 1000 own entries fit under the cap once foreign ones are dropped"
    );
    assert_eq!(kept.len(), 1000);
}

#[test]
fn cap_still_applies_when_the_prefilter_is_off() {
    let listing: Vec<SnapshotListEntry> = (0..(MAX_RETURNED_SNAPSHOTS + 10))
        .map(|i| entry(&format!("h{i}"), "checkout"))
        .collect();
    let PreparedCatalog {
        entries: kept,
        truncated,
        foreign_suffix_dropped: dropped,
        ..
    } = prepare_catalog_entries(listing, None, MAX_RETURNED_SNAPSHOTS, 1);
    assert_eq!(dropped, 0);
    assert!(truncated);
    assert_eq!(kept.len(), MAX_RETURNED_SNAPSHOTS);
}

#[test]
fn bare_hostname_foreign_entries_are_not_prefiltered_and_still_count_against_the_cap() {
    // A bare hostname (no `.`) is never classified ForeignCluster — the mover
    // cannot resolve it without a namespace lookup only the controller can do —
    // so it survives the prefilter and still occupies a cap slot.
    let listing = vec![entry("a", "ghost")];
    let (kept, dropped) = apply_foreign_prefilter(listing, Some("east"));
    assert_eq!(kept.len(), 1);
    assert_eq!(dropped, 0);
}
