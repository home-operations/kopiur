//! `apply_foreign_prefilter` / `prepare_catalog_entries`: foreign-cluster
//! entries are dropped before the cap counts.

use super::*;

// --- apply_foreign_prefilter / prepare_catalog_entries ---

fn entry(id: &str, host: &str) -> SnapshotListEntry {
    let now = chrono::Utc::now();
    kopiur_kopia::testutil::entry(id)
        .source("u", host, "/p")
        .times(now - chrono::Duration::seconds(60), now)
        .build()
}

#[test]
fn foreign_prefilter_drops_only_foreign_cluster_suffixed_entries() {
    let listing = vec![
        entry("a", "billing.east"),
        entry("b", "billing.west"),
        entry("c", "checkout"),
    ];
    let (kept, dropped) = apply_foreign_prefilter(listing, Some(east()));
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
    } = prepare_catalog_entries(listing, Some(east()), MAX_RETURNED_SNAPSHOTS, 1);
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
    let (kept, dropped) = apply_foreign_prefilter(listing, Some(east()));
    assert_eq!(kept.len(), 1);
    assert_eq!(dropped, 0);
}

// --- recorded under a kopia server login ---

/// With `snapshotIdentity: Login` the recorded hostname is the login's. A policy's own
/// hostname, which carries the cluster, is in the path.
#[test]
fn login_mode_reads_the_hostname_from_the_path() {
    let login = kopiur_api::backend::ServerLogin::new("kopiur", "backup.west").unwrap();
    let now = chrono::Utc::now();
    let entry = |id: &str, user: &str, host: &str, path: &str| {
        kopiur_kopia::testutil::entry(id)
            .source(user, host, path)
            .times(now, now)
            .build()
    };
    let listing = vec![
        // This cluster's, although the login's own hostname reads like another's.
        entry("own", "kopiur", "backup.west", "/billing.east/pg/data"),
        entry("bare", "kopiur", "backup.west", "/billing/pg/data"),
        entry(
            "other-cluster",
            "kopiur",
            "backup.west",
            "/billing.west/pg/data",
        ),
        entry("undecodable", "kopiur", "backup.west", "/data"),
        entry(
            "bad-escape",
            "kopiur",
            "backup.west",
            "/billing%2f.east/pg/data",
        ),
        // Of the right shape, but someone else's.
        entry(
            "other-user",
            "alice",
            "backup.west",
            "/billing.east/pg/data",
        ),
        entry("other-host", "kopiur", "home.east", "/billing.east/pg/data"),
    ];
    let prefilter = |recorded_as| ForeignPrefilter {
        cluster: "east",
        recorded_as,
    };
    let kept = |recorded_as| {
        let (kept, dropped) =
            apply_foreign_prefilter(listing.clone(), Some(prefilter(recorded_as)));
        assert_eq!(kept.len() + dropped as usize, listing.len());
        kept.into_iter().map(|e| e.id).collect::<Vec<_>>()
    };
    assert_eq!(kept(RecordedAs::Login(&login)), ["own", "bare"]);
    assert_eq!(kept(RecordedAs::Policy), ["other-host"]);
}
