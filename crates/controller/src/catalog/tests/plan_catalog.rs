use super::*;

#[test]
fn materializes_unseen_entries_and_dedups_existing() {
    let listing = vec![
        entry("aaa", ("u", "h", "/p"), t(10)),
        entry("bbb", ("u", "h", "/p"), t(5)),
    ];
    let rows = vec![row("r-aaa", "aaa", Some(t(10)))];
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        None,
        Utc::now(),
    );
    assert_eq!(ids(&plan), vec!["bbb"]);
    assert!(plan.expire.is_empty());
}

#[test]
fn plan_catalog_steady_state_is_idempotent() {
    // Converged state: rows exactly mirror the keep-set (retain caps
    // applied), produced ids stable, complete listing → a re-scan must plan
    // NOTHING. Any create or expire here would repeat every refresh
    // interval as visible CR churn.
    let listing = vec![
        entry("a1", ("u", "a", "/p"), t(30)),
        entry("a2", ("u", "a", "/p"), t(20)),
        entry("a3", ("u", "a", "/p"), t(10)),
        entry("ours", ("app", "ns", "/data"), t(5)),
    ];
    let produced: BTreeSet<String> = ["ours".to_string()].into();
    let retain = CatalogRetain {
        per_identity: Some(2),
        max_age_days: None,
    };
    // The materialized state a prior scan under this config produced:
    // the 2 newest of identity `a` (a1 over the cap, `ours` produced).
    let rows = vec![
        row("r-a3", "a3", Some(t(10))),
        row("r-a2", "a2", Some(t(20))),
    ];
    let plan = plan_catalog(
        &rows,
        &produced,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        Some(&retain),
        Utc::now(),
    );
    assert!(
        plan.create.is_empty(),
        "steady state creates nothing: {:?}",
        ids(&plan)
    );
    assert!(
        plan.expire.is_empty(),
        "steady state expires nothing: {:?}",
        expired(&plan)
    );
}

#[test]
fn produced_snapshots_never_become_discovered_rows() {
    // A rescan of a repository this cluster writes to must not duplicate its
    // own scheduled/manual backups as discovered rows.
    let listing = vec![
        entry("ours", ("app", "ns", "/data"), t(5)),
        entry("foreign", ("legacy", "old-host", "/data"), t(7)),
    ];
    let produced: BTreeSet<String> = ["ours".to_string()].into();
    let plan = plan_catalog(
        &[],
        &produced,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        None,
        Utc::now(),
    );
    assert_eq!(ids(&plan), vec!["foreign"]);
}

#[test]
fn a_stale_discovered_row_shadowing_a_produced_snapshot_is_expired() {
    // Cleanup path for rows created by the old (pre-dedup) scan.
    let listing = vec![entry("ours", ("app", "ns", "/data"), t(5))];
    let produced: BTreeSet<String> = ["ours".to_string()].into();
    let rows = vec![row("r-ours", "ours", Some(t(5)))];
    let plan = plan_catalog(
        &rows,
        &produced,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        None,
        Utc::now(),
    );
    assert!(plan.create.is_empty());
    assert_eq!(expired(&plan), vec!["r-ours"]);
}

#[test]
fn per_identity_cap_is_per_identity_not_global() {
    // Identity A has 3 snapshots, identity B has 1; perIdentity=2 must keep
    // the 2 newest of A AND B's single one (a global cap would starve B).
    let listing = vec![
        entry("a1", ("u", "a", "/p"), t(30)),
        entry("a2", ("u", "a", "/p"), t(20)),
        entry("a3", ("u", "a", "/p"), t(10)),
        entry("b1", ("u", "b", "/p"), t(40)),
    ];
    let retain = CatalogRetain {
        per_identity: Some(2),
        max_age_days: None,
    };
    let plan = plan_catalog(
        &[],
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        Some(&retain),
        Utc::now(),
    );
    let mut got = ids(&plan);
    got.sort();
    assert_eq!(got, vec!["a2", "a3", "b1"]);
}

#[test]
fn per_identity_zero_disables_materialization() {
    let listing = vec![entry("aaa", ("u", "h", "/p"), t(5))];
    let retain = CatalogRetain {
        per_identity: Some(0),
        max_age_days: None,
    };
    let plan = plan_catalog(
        &[],
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        Some(&retain),
        Utc::now(),
    );
    assert!(plan.create.is_empty());
}

#[test]
fn over_cap_rows_are_expired_oldest_first_semantics() {
    // 3 rows exist for one identity; perIdentity=1 keeps only the newest and
    // expires the other two CRs (never the kopia snapshots).
    let listing = vec![
        entry("a1", ("u", "a", "/p"), t(30)),
        entry("a2", ("u", "a", "/p"), t(20)),
        entry("a3", ("u", "a", "/p"), t(10)),
    ];
    let rows = vec![
        row("r-a1", "a1", Some(t(30))),
        row("r-a2", "a2", Some(t(20))),
        row("r-a3", "a3", Some(t(10))),
    ];
    let retain = CatalogRetain {
        per_identity: Some(1),
        max_age_days: None,
    };
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        Some(&retain),
        Utc::now(),
    );
    assert!(plan.create.is_empty());
    let mut gone = expired(&plan);
    gone.sort();
    assert_eq!(gone, vec!["r-a1", "r-a2"]);
}

#[test]
fn max_age_days_excludes_old_snapshots_and_expires_their_rows() {
    let old = Utc::now() - chrono::Duration::days(120);
    let listing = vec![
        entry("old", ("u", "h", "/p"), old),
        entry("new", ("u", "h", "/p"), t(5)),
    ];
    let rows = vec![row("r-old", "old", Some(old))];
    let retain = CatalogRetain {
        per_identity: None,
        max_age_days: Some(90),
    };
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        Some(&retain),
        Utc::now(),
    );
    assert_eq!(ids(&plan), vec!["new"]);
    assert_eq!(expired(&plan), vec!["r-old"]);
}

#[test]
fn absent_rows_expire_only_when_the_listing_is_complete() {
    // The row's snapshot was deleted repository-side.
    let rows = vec![row("r-gone", "gone", Some(t(10)))];
    let listing = vec![entry("still", ("u", "h", "/p"), t(5))];
    // Complete listing → stale row expires.
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        None,
        Utc::now(),
    );
    assert_eq!(expired(&plan), vec!["r-gone"]);
    // Truncated listing → absence is unknowable; the row survives.
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &partial(),
        None,
        Utc::now(),
    );
    assert!(plan.expire.is_empty());
}

#[test]
fn truncated_listing_still_expires_rows_it_can_see_are_over_cap() {
    let listing = vec![
        entry("a1", ("u", "a", "/p"), t(30)),
        entry("a2", ("u", "a", "/p"), t(10)),
    ];
    let rows = vec![
        row("r-a1", "a1", Some(t(30))),
        row("r-a2", "a2", Some(t(10))),
    ];
    let retain = CatalogRetain {
        per_identity: Some(1),
        max_age_days: None,
    };
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        &listing,
        &partial(),
        Some(&retain),
        Utc::now(),
    );
    assert_eq!(expired(&plan), vec!["r-a1"]);
}
