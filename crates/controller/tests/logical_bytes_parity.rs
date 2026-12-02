//! Single-home pin (issue #476): the controller's window fallback for
//! `storageStats.totalSizeBytes` IS the mover's `logical_bytes_under_management`
//! (re-exported, not copied), so the reported size cannot jump with the mover
//! version. These smoke tests drive it through the controller path, pin the
//! saturating sum, and check the mover pipeline agrees. Hermetic: no cluster.

use kopiur_kopia::{SnapshotListEntry, SnapshotSource, SnapshotStats};

fn entry(id: &str, user: &str, path: &str, secs: i64, size: u64) -> SnapshotListEntry {
    let t0 = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    SnapshotListEntry {
        id: id.into(),
        source: SnapshotSource {
            user_name: user.into(),
            host: "ns".into(),
            path: path.into(),
        },
        description: String::new(),
        start_time: t0 + chrono::Duration::seconds(secs - 30),
        end_time: t0 + chrono::Duration::seconds(secs),
        stats: SnapshotStats {
            total_size: size,
            ..Default::default()
        },
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

/// Every shape the two implementations must treat identically: several
/// snapshots per source (newest wins), the same path under two users (one
/// source — both key by path), an `end_time` tie with different sizes (the
/// first-listed wins), a source listed out of time order, and a size past
/// `i64::MAX` (saturates per entry).
fn fixture() -> Vec<SnapshotListEntry> {
    vec![
        entry("a1", "a", "/pvc/a", 10, 100),
        entry("a2", "a", "/pvc/a", 20, 150),
        entry("a0", "a", "/pvc/a", 5, 999),
        entry("b1", "b", "/pvc/a", 15, 7),
        entry("c1", "c", "/pvc/c", 40, 1),
        entry("c2", "c", "/pvc/c", 40, 2),
        entry("d1", "d", "/pvc/d", 50, 3_000_000_000),
        entry("e1", "e", "/pvc/e", 1, 0),
    ]
}

#[test]
fn controller_logical_bytes_is_the_mover_kernel() {
    let listing = fixture();
    let controller = kopiur_controller::repository::logical_bytes_under_management(&listing);
    assert_eq!(controller, 150 + 1 + 3_000_000_000, "pinned expected value");
    // Reversed order: the c1/c2 end_time tie resolves to the other entry.
    let mut reversed = listing;
    reversed.reverse();
    assert_eq!(
        kopiur_controller::repository::logical_bytes_under_management(&reversed),
        150 + 2 + 3_000_000_000,
    );
    assert_eq!(
        kopiur_controller::repository::logical_bytes_under_management(&[]),
        0
    );
}

/// The arbiter's X-7 verdict: the sum SATURATES at `i64::MAX` (the former
/// controller copy `.sum()`ed — a debug panic / release wrap to negative).
#[test]
fn logical_bytes_sum_saturates() {
    // Two sources each already at i64::MAX: one per-entry saturation (u64::MAX)
    // and one exact i64::MAX.
    let two_max = vec![
        entry("x", "x", "/pvc/x", 1, u64::MAX),
        entry("y", "y", "/pvc/y", 1, i64::MAX as u64),
    ];
    assert_eq!(
        kopiur_controller::repository::logical_bytes_under_management(&two_max),
        i64::MAX
    );
    assert_eq!(
        kopiur_mover::bootstrap::logical_bytes_under_management(&two_max),
        i64::MAX
    );
}

/// Through the real mover pipeline: `prepare_catalog_entries`' `logical_bytes`
/// over the FULL post-prefilter listing equals the controller's computation over
/// that same listing, even when the returned window is capped far below it.
#[test]
fn prepared_catalog_logical_bytes_match_the_controller_over_the_full_listing() {
    let listing = fixture();
    let expected = kopiur_controller::repository::logical_bytes_under_management(&listing);
    let prepared = kopiur_mover::bootstrap::prepare_catalog_entries(listing, None, 1, 1);
    assert_eq!(prepared.entries.len(), 1);
    assert_eq!(prepared.logical_bytes, expected);
}
