use super::*;

// --- #476: absence expiry past the materialization window ---------------

/// Issue #476. The mover caps the entries it returns, so on a repository
/// larger than the window EVERY scan is truncated. Rows for snapshots a
/// peer cluster deleted are absent from the window AND from the repository
/// — before the fix they could never expire and piled up without bound.
/// With the membership digest the planner can tell "deleted" from "out of
/// the window": deleted rows expire, still-present ones are kept.
#[test]
fn issue_476_capped_listing_expires_rows_whose_snapshots_are_gone() {
    // A window of 3 entries (the mover returned only these).
    let listing = vec![
        entry("w1", ("u", "h", "/a"), t(10)),
        entry("w2", ("u", "h", "/b"), t(20)),
        entry("w3", ("u", "h", "/c"), t(30)),
    ];
    // Pre-existing discovered rows for snapshots OUTSIDE the window.
    let rows = vec![
        // Deleted repository-side (by the peer's GFS retention).
        id_row("r-gone1", "gone1", ("peer", "h", "/x"), Some(t(900))),
        id_row("r-gone2", "gone2", ("peer", "h", "/y"), Some(t(800))),
        // Still in the repository, just not in the window.
        id_row("r-kept", "kept", ("peer", "h", "/z"), Some(t(700))),
    ];
    // The digest covers the window ids plus the present-but-out-of-window id.
    let coverage = capped(["w1", "w2", "w3", "kept"]);
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &coverage,
        None,
        Utc::now(),
    );
    let mut gone = expired(&plan);
    gone.sort_unstable();
    assert_eq!(
        gone,
        vec!["r-gone1", "r-gone2"],
        "rows whose snapshots are gone must expire even though the listing was capped"
    );
    let mut created = ids(&plan);
    created.sort_unstable();
    assert_eq!(created, vec!["w1", "w2", "w3"]);
}

/// A `Capped` digest holding exactly the listing's ids says nothing the
/// listing doesn't: the plan must be identical to `Complete`'s, over every
/// shape of fixture the existing tests use (rows in/out of the listing,
/// produced, foreign-ignored, perIdentity, maxAgeDays).
#[test]
fn capped_with_a_digest_of_exactly_the_listing_plans_like_complete() {
    let old = Utc::now() - chrono::Duration::days(120);
    let listing = vec![
        entry("a1", ("u", "a", "/p"), t(30)),
        entry("a2", ("u", "a", "/p"), t(20)),
        entry("a3", ("u", "a", "/p"), t(10)),
        entry("b1", ("u", "b", "/p"), t(40)),
        entry("ours", ("app", "ns", "/data"), t(5)),
        entry("foreign", ("u", "billing.west", "/p"), t(3)),
        entry("old", ("u", "h", "/p"), old),
    ];
    let rows = [
        id_row("r-a1", "a1", ("u", "a", "/p"), Some(t(30))),
        row("r-a2", "a2", Some(t(20))),
        row("r-ours", "ours", Some(t(5))),
        row("r-foreign", "foreign", Some(t(3))),
        row("r-old", "old", Some(old)),
        id_row("r-gone", "gone", ("u", "a", "/p"), Some(t(1))),
        row("r-gone-bare", "gone-bare", None),
    ];
    let produced: BTreeSet<String> = ["ours".to_string()].into();
    let foreign: BTreeSet<String> = ["foreign".to_string()].into();
    let retains = [
        None,
        Some(CatalogRetain {
            per_identity: Some(1),
            max_age_days: None,
        }),
        Some(CatalogRetain {
            per_identity: Some(2),
            max_age_days: Some(90),
        }),
        Some(CatalogRetain {
            per_identity: Some(0),
            max_age_days: None,
        }),
    ];
    let coverage = capped(listing.iter().map(|e| e.id.as_str()));
    let now = Utc::now();
    for retain in &retains {
        for rows in [&rows[..], &[]] {
            let complete = plan_ids(
                rows,
                &produced,
                &foreign,
                &BTreeSet::new(),
                &listing,
                &ListingCoverage::Complete,
                retain.as_ref(),
                now,
            );
            let as_capped = plan_ids(
                rows,
                &produced,
                &foreign,
                &BTreeSet::new(),
                &listing,
                &coverage,
                retain.as_ref(),
                now,
            );
            assert_eq!(complete, as_capped, "retain={retain:?}");
        }
    }
}

/// Partial (membership unknown) still cannot prove a row's snapshot gone,
/// but `maxAgeDays` is decided from the row's own end time, so an
/// out-of-window row beyond it expires whether or not its snapshot still
/// exists — as do produced-shadowing and foreign-ignored rows. `perIdentity`
/// deliberately does NOT reach out-of-window rows under Partial (see
/// `row_rank_cap`): the window can't be trusted as each identity's newest
/// prefix, so ranking against it could expire newer, present snapshots.
#[test]
fn partial_coverage_bounds_out_of_window_rows_by_age_produced_and_foreign() {
    let listing = vec![entry("a-win", ("u", "a", "/p"), t(5))];
    let rows = vec![
        // Identity a: the window already fills its single slot.
        id_row("r-a-win", "a-win", ("u", "a", "/p"), Some(t(5))),
        id_row("r-a-out", "a-out", ("u", "a", "/p"), Some(t(50))),
        // Identity b: nothing in the window → one slot, newest wins.
        id_row("r-b-new", "b-new", ("u", "b", "/p"), Some(t(10))),
        id_row("r-b-old", "b-old", ("u", "b", "/p"), Some(t(20))),
        // Beyond maxAgeDays by the row's own end time.
        id_row(
            "r-c-aged",
            "c-aged",
            ("u", "c", "/p"),
            Some(Utc::now() - chrono::Duration::days(120)),
        ),
        // No identity and no end time: cannot be ranked or aged → kept.
        row("r-bare", "bare", None),
        // Shadowing a produced snapshot → expired.
        id_row("r-ours", "ours", ("u", "d", "/p"), Some(t(3))),
        // Its host decided ForeignIgnored → expired.
        id_row("r-foreign", "frgn", ("u", "ghost", "/p"), Some(t(3))),
    ];
    let retain = CatalogRetain {
        per_identity: Some(1),
        max_age_days: Some(90),
    };
    let (created, gone) = plan_ids(
        &rows,
        &["ours".to_string()].into(),
        &BTreeSet::new(),
        &["frgn".to_string()].into(),
        &listing,
        &partial(),
        Some(&retain),
        Utc::now(),
    );
    assert!(created.is_empty(), "{created:?}");
    assert_eq!(gone, vec!["r-c-aged", "r-foreign", "r-ours"]);

    // Without retain, Partial keeps every out-of-window row it cannot
    // disprove (today's truncated behavior), still dropping produced/foreign.
    let (_, gone) = plan_ids(
        &rows,
        &["ours".to_string()].into(),
        &BTreeSet::new(),
        &["frgn".to_string()].into(),
        &listing,
        &partial(),
        None,
        Utc::now(),
    );
    assert_eq!(gone, vec!["r-foreign", "r-ours"]);
}

/// Two CRs can carry one snapshot id (e.g. a row left in an old namespace).
/// They collapse to ONE candidate, so they share a single `perIdentity` slot
/// and survive or expire together — never one consuming the other's slot.
#[test]
fn duplicate_rows_for_one_out_of_window_id_share_a_slot() {
    let listing = vec![entry("w", ("u", "other", "/p"), t(1))];
    let mut dup = id_row("r-d1-b", "d1", ("u", "a", "/p"), Some(t(10)));
    dup.namespace = "ns-b".into();
    let rows = vec![
        id_row("r-d1-a", "d1", ("u", "a", "/p"), Some(t(10))),
        dup,
        id_row("r-d0", "d0", ("u", "a", "/p"), Some(t(20))),
    ];
    let retain = CatalogRetain {
        per_identity: Some(1),
        max_age_days: None,
    };
    let (_, gone) = plan_ids(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &capped(["w", "d0", "d1"]),
        Some(&retain),
        Utc::now(),
    );
    assert_eq!(gone, vec!["r-d0"], "the duplicates share one slot");
    // Under Partial, perIdentity does not rank out-of-window rows at all.
    let (_, gone) = plan_ids(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &partial(),
        Some(&retain),
        Utc::now(),
    );
    assert!(gone.is_empty(), "{gone:?}");
}

/// An old mover truncates WITHOUT sorting, so its window can hold an
/// identity's OLDER snapshot while a newer one sits outside it. The window
/// entry was seen; the out-of-window row was not — it may only take slots
/// the window left over, never displace the window's keep.
#[test]
fn partial_never_expires_an_out_of_window_row_by_per_identity() {
    // An OLD mover's window is kopia's oldest-first-per-source slice, so the
    // window can hold an identity's OLDEST snapshot while its newest ones sit
    // outside. Ranking out-of-window rows against that window would expire
    // `r-a-new` — a row whose snapshot is newer AND (for all we know) still
    // present. Under Partial neither the window order nor presence can be
    // trusted, so `perIdentity` does not reach out-of-window rows; both stay.
    let listing = vec![entry("a-old", ("u", "a", "/p"), t(100))];
    let rows = vec![
        id_row("r-a-old", "a-old", ("u", "a", "/p"), Some(t(100))),
        id_row("r-a-new", "a-new", ("u", "a", "/p"), Some(t(5))),
        id_row("r-a-newer", "a-newer", ("u", "a", "/p"), Some(t(1))),
    ];
    let retain = CatalogRetain {
        per_identity: Some(1),
        max_age_days: None,
    };
    let (created, gone) = plan_ids(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &partial(),
        Some(&retain),
        Utc::now(),
    );
    assert!(created.is_empty());
    assert!(
        gone.is_empty(),
        "nothing present may expire by rank under Partial: {gone:?}"
    );
}

#[test]
fn partial_still_bounds_out_of_window_rows_by_max_age() {
    // maxAgeDays is decided from the row's OWN end time — sound under any
    // coverage, so it keeps bounding a Partial repository's rows.
    let listing = vec![entry("w", ("u", "a", "/p"), t(1))];
    let rows = vec![
        id_row("r-w", "w", ("u", "a", "/p"), Some(t(1))),
        id_row(
            "r-ancient",
            "ancient",
            ("u", "a", "/p"),
            Some(Utc::now() - chrono::Duration::days(400)),
        ),
        id_row("r-recent", "recent", ("u", "a", "/p"), Some(t(30))),
    ];
    let retain = CatalogRetain {
        per_identity: None,
        max_age_days: Some(90),
    };
    let (_, gone) = plan_ids(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &partial(),
        Some(&retain),
        Utc::now(),
    );
    assert_eq!(gone, vec!["r-ancient"]);
}

/// Under `Capped`, presence is decided per row: present rows are kept
/// (subject to retain), absent ones expire — identity or not.
#[test]
fn capped_presence_is_per_row_and_retain_still_applies() {
    let listing = vec![entry("w", ("u", "a", "/p"), t(1))];
    let rows = vec![
        row("r-bare-present", "bare-present", None),
        row("r-bare-gone", "bare-gone", None),
        id_row(
            "r-aged-present",
            "aged-present",
            ("u", "b", "/p"),
            Some(Utc::now() - chrono::Duration::days(120)),
        ),
        id_row("r-foreign", "frgn", ("u", "ghost", "/p"), Some(t(3))),
    ];
    let retain = CatalogRetain {
        per_identity: None,
        max_age_days: Some(90),
    };
    let (_, gone) = plan_ids(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &["frgn".to_string()].into(),
        &listing,
        &capped(["w", "bare-present", "aged-present", "frgn"]),
        Some(&retain),
        Utc::now(),
    );
    assert_eq!(gone, vec!["r-aged-present", "r-bare-gone", "r-foreign"]);
}
