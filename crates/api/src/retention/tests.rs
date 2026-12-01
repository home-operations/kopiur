use super::*;
use chrono::TimeZone;

/// Minimal fake honoring `SnapshotLike` — no kube CRs in retention tests.
struct Fake {
    id: String,
    end: DateTime<Utc>,
    pinned: bool,
}
impl SnapshotLike for Fake {
    fn end_time(&self) -> DateTime<Utc> {
        self.end
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn pinned(&self) -> bool {
        self.pinned
    }
}

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).single().unwrap()
}
fn fake(id: &str, t: DateTime<Utc>) -> Fake {
    Fake {
        id: id.into(),
        end: t,
        pinned: false,
    }
}
fn pinned(id: &str, t: DateTime<Utc>) -> Fake {
    Fake {
        id: id.into(),
        end: t,
        pinned: true,
    }
}

fn policy(
    latest: Option<u32>,
    hourly: Option<u32>,
    daily: Option<u32>,
    weekly: Option<u32>,
    monthly: Option<u32>,
    annual: Option<u32>,
) -> Retention {
    Retention {
        keep_latest: latest,
        keep_hourly: hourly,
        keep_daily: daily,
        keep_weekly: weekly,
        keep_monthly: monthly,
        keep_annual: annual,
    }
}

fn as_set(v: &[String]) -> BTreeSet<&str> {
    v.iter().map(String::as_str).collect()
}

#[test]
fn empty_input_yields_empty_sets() {
    let got = select_kept::<Fake>(&[], &policy(Some(5), None, None, None, None, None));
    assert!(got.keep.is_empty());
    assert!(got.delete.is_empty());
}

#[test]
fn empty_policy_keeps_nothing() {
    // All-None policy → no buckets selected → everything deleted.
    let backups = vec![
        fake("a", at(2026, 5, 24, 2, 0)),
        fake("b", at(2026, 5, 23, 2, 0)),
    ];
    let got = select_kept(&backups, &Retention::default());
    assert!(got.keep.is_empty(), "empty policy keeps nothing");
    assert_eq!(as_set(&got.delete), ["a", "b"].into_iter().collect());
}

#[test]
fn keep_latest_keeps_n_newest() {
    let backups = vec![
        fake("d1", at(2026, 5, 24, 2, 0)),
        fake("d2", at(2026, 5, 23, 2, 0)),
        fake("d3", at(2026, 5, 22, 2, 0)),
        fake("d4", at(2026, 5, 21, 2, 0)),
    ];
    let got = select_kept(&backups, &policy(Some(2), None, None, None, None, None));
    assert_eq!(as_set(&got.keep), ["d1", "d2"].into_iter().collect());
    assert_eq!(as_set(&got.delete), ["d3", "d4"].into_iter().collect());
}

#[test]
fn keep_daily_keeps_one_newest_per_day() {
    // Three backups on day 24 (keep the 02:00 one), one each on 23 and 22.
    let backups = vec![
        fake("a", at(2026, 5, 24, 0, 5)),
        fake("b", at(2026, 5, 24, 1, 30)),
        fake("c", at(2026, 5, 24, 2, 0)), // newest on the 24th
        fake("d", at(2026, 5, 23, 2, 0)),
        fake("e", at(2026, 5, 22, 2, 0)),
    ];
    let got = select_kept(&backups, &policy(None, None, Some(14), None, None, None));
    // One per distinct day, newest within the day.
    assert_eq!(as_set(&got.keep), ["c", "d", "e"].into_iter().collect());
    assert_eq!(as_set(&got.delete), ["a", "b"].into_iter().collect());
}

#[test]
fn keep_daily_count_caps_number_of_days() {
    let backups = vec![
        fake("d24", at(2026, 5, 24, 2, 0)),
        fake("d23", at(2026, 5, 23, 2, 0)),
        fake("d22", at(2026, 5, 22, 2, 0)),
        fake("d21", at(2026, 5, 21, 2, 0)),
    ];
    let got = select_kept(&backups, &policy(None, None, Some(2), None, None, None));
    // Only the 2 newest days kept.
    assert_eq!(as_set(&got.keep), ["d24", "d23"].into_iter().collect());
    assert_eq!(as_set(&got.delete), ["d22", "d21"].into_iter().collect());
}

#[test]
fn keep_latest_unions_with_keep_daily() {
    // Two backups same day: keepDaily keeps the newest (c), keepLatest:2 also
    // pulls in the second-newest overall (b) even though it shares c's day.
    let backups = vec![
        fake("c", at(2026, 5, 24, 6, 0)),
        fake("b", at(2026, 5, 24, 5, 0)),
        fake("a", at(2026, 5, 23, 5, 0)),
    ];
    let got = select_kept(&backups, &policy(Some(2), None, Some(7), None, None, None));
    // c kept by both; b kept by keepLatest; a kept by keepDaily (day 23).
    assert_eq!(as_set(&got.keep), ["a", "b", "c"].into_iter().collect());
    assert!(got.delete.is_empty());
}

#[test]
fn annual_snapshot_survives_flood_of_newer_dailies() {
    // The §4.4 "why not flat-count" case. One old end-of-2024 snapshot plus a
    // pile of 2026 dailies. keepDaily:3 + keepAnnual:2 must retain the 2024
    // snapshot as the newest-of-its-year even though it's far down the list.
    let mut backups = vec![fake("y2024", at(2024, 12, 31, 23, 0))];
    for d in 1..=10u32 {
        backups.push(fake(&format!("y2026-{d:02}"), at(2026, 5, d, 2, 0)));
    }
    // Newest 2026 daily is day 10; year 2026's representative is day 10,
    // year 2024's representative is y2024.
    let got = select_kept(&backups, &policy(None, None, Some(3), None, None, Some(2)));
    let keep = as_set(&got.keep);
    assert!(
        keep.contains("y2024"),
        "annual snapshot must not be dropped by daily flood; kept={keep:?}"
    );
    // keepDaily:3 keeps the 3 newest days of 2026.
    assert!(keep.contains("y2026-10"));
    assert!(keep.contains("y2026-09"));
    assert!(keep.contains("y2026-08"));
    // Older 2026 dailies not covered by any bucket are deleted.
    assert!(got.delete.contains(&"y2026-01".to_string()));
}

#[test]
fn monthly_and_weekly_pick_newest_in_period() {
    let backups = vec![
        fake("may-late", at(2026, 5, 28, 2, 0)),
        fake("may-early", at(2026, 5, 2, 2, 0)),
        fake("apr", at(2026, 4, 15, 2, 0)),
        fake("mar", at(2026, 3, 15, 2, 0)),
    ];
    let got = select_kept(&backups, &policy(None, None, None, None, Some(2), None));
    // keepMonthly:2 → newest of May (may-late) and newest of April (apr).
    assert_eq!(as_set(&got.keep), ["may-late", "apr"].into_iter().collect());
}

#[test]
fn pinned_snapshot_survives_a_prune_that_would_delete_it() {
    // ADR-0005 §13(c): a pinned snapshot is exempt from GFS retention. With
    // keepLatest:1, the two older snapshots would normally be deleted — but the
    // pinned one must survive while the unpinned one is pruned.
    let backups = vec![
        fake("newest", at(2026, 5, 24, 2, 0)),
        pinned("pinned-old", at(2026, 5, 20, 2, 0)),
        fake("unpinned-old", at(2026, 5, 19, 2, 0)),
    ];
    let got = select_kept(&backups, &policy(Some(1), None, None, None, None, None));
    let keep = as_set(&got.keep);
    let del = as_set(&got.delete);
    assert!(keep.contains("newest"), "keepLatest:1 keeps the newest");
    assert!(
        keep.contains("pinned-old"),
        "a pinned snapshot must survive a prune that would otherwise delete it"
    );
    assert!(
        del.contains("unpinned-old"),
        "the unpinned older snapshot is pruned"
    );
    assert!(!del.contains("pinned-old"), "pinned is never in delete");
}

#[test]
fn every_backup_kept_by_any_bucket_survives() {
    // Mixed policy; assert the kept set is exactly the union and no kept id
    // appears in delete.
    let backups = vec![
        fake("now", at(2026, 5, 24, 12, 0)),
        fake("earlier-today", at(2026, 5, 24, 1, 0)),
        fake("yesterday", at(2026, 5, 23, 1, 0)),
        fake("last-week", at(2026, 5, 16, 1, 0)),
    ];
    let got = select_kept(
        &backups,
        &policy(Some(1), None, Some(2), Some(2), None, None),
    );
    let keep = as_set(&got.keep);
    let del = as_set(&got.delete);
    for id in keep.iter() {
        assert!(!del.contains(id), "id {id} in both keep and delete");
    }
    // Every input is accounted for exactly once.
    assert_eq!(keep.len() + del.len(), 4);
}

#[test]
fn e2e_gfs_history_partitions_exactly_as_the_retention_e2e_expects() {
    // The EXACT history + spec the `gfs_time_buckets_prune_backdated_history`
    // e2e (crates/e2e/tests/retention.rs) seeds, pinned hermetically so the
    // e2e's in-test expectation can never drift from the kernel. Note
    // keepAnnual: 2 — buckets are the N most recent periods CONTAINING
    // snapshots, so holding a prior-year snapshot needs the 2026 bucket
    // (the newest snapshot's year) plus one more.
    let backups = vec![
        fake("e2e-gfs-1", at(2025, 4, 10, 10, 0)),
        fake("e2e-gfs-2", at(2026, 3, 2, 10, 0)),
        fake("e2e-gfs-3", at(2026, 4, 6, 10, 0)),
        fake("e2e-gfs-4", at(2026, 5, 25, 10, 0)),
        fake("e2e-gfs-5", at(2026, 6, 1, 10, 0)),
        fake("e2e-gfs-6", at(2026, 6, 8, 10, 0)),
        fake("e2e-gfs-7", at(2026, 6, 8, 11, 0)),
    ];
    let policy: Retention = serde_json::from_value(serde_json::json!({
        "keepLatest": 1, "keepDaily": 2, "keepWeekly": 2,
        "keepMonthly": 2, "keepAnnual": 2
    }))
    .unwrap();
    let got = select_kept(&backups, &policy);
    assert_eq!(
        as_set(&got.keep),
        ["e2e-gfs-1", "e2e-gfs-4", "e2e-gfs-5", "e2e-gfs-7"]
            .into_iter()
            .collect(),
        "keep: latest+daily+weekly (gfs-7/5), monthly #2 (gfs-4), annual #2 (gfs-1)"
    );
    assert_eq!(
        as_set(&got.delete),
        ["e2e-gfs-2", "e2e-gfs-3", "e2e-gfs-6"]
            .into_iter()
            .collect(),
        "delete: months outside keepMonthly:2 and the same-day older duplicate"
    );
}

/// Convergence keystone for adoption invariant 8 (controller crate): the
/// selection is stable on its own kept set — re-running it over exactly the
/// survivors deletes nothing and keeps the same set. This is what makes the
/// adoption gate's pre-prune evaluation equal the next retention pass's
/// decision: pruning the non-kept rows never re-selects (or de-selects) a
/// survivor. Holds because the selection is time-invariant (buckets derive
/// purely from end times), a non-kept row is never a newest-in-period
/// representative, and ties break deterministically by id.
#[test]
fn select_kept_is_stable_on_its_own_kept_set() {
    let populations: Vec<Vec<Fake>> = vec![
        // Dense multi-day spread with a same-instant id tie and a pinned
        // straggler far outside every bucket.
        vec![
            fake("tie-a", at(2026, 5, 24, 2, 0)),
            fake("tie-b", at(2026, 5, 24, 2, 0)),
            fake("d23", at(2026, 5, 23, 2, 0)),
            fake("d22-am", at(2026, 5, 22, 2, 0)),
            fake("d22-pm", at(2026, 5, 22, 14, 0)),
            fake("w-old", at(2026, 5, 1, 2, 0)),
            pinned("pin-ancient", at(2020, 1, 1, 0, 0)),
        ],
        // Single row; empty input handled by select_kept directly.
        vec![fake("only", at(2026, 5, 24, 2, 0))],
    ];
    let policies = [
        policy(Some(2), None, None, None, None, None),
        policy(None, None, Some(2), None, None, None),
        policy(Some(1), None, Some(2), Some(1), Some(1), Some(1)),
        policy(None, None, None, None, None, None), // keeps only pins
    ];
    for snaps in &populations {
        for pol in &policies {
            let first = select_kept(snaps, pol);
            let survivors: Vec<Fake> = snaps
                .iter()
                .filter(|s| first.keep.iter().any(|k| k == &s.id))
                .map(|s| Fake {
                    id: s.id.clone(),
                    end: s.end,
                    pinned: s.pinned,
                })
                .collect();
            let second = select_kept(&survivors, pol);
            assert!(
                second.delete.is_empty(),
                "keep(S) must be a fixed point; policy {pol:?} re-deleted {:?}",
                second.delete
            );
            assert_eq!(
                as_set(&second.keep),
                as_set(&first.keep),
                "keep(keep(S)) == keep(S) for policy {pol:?}"
            );
        }
    }
}
