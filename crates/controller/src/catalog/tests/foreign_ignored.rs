use super::*;

// --- plan_catalog: foreign_ignored_ids interaction ---

#[test]
fn foreign_ignored_ids_are_excluded_from_creation() {
    let listing = vec![
        entry("own", ("u", "billing", "/p"), t(5)),
        entry("foreign", ("u", "billing.west", "/p"), t(3)),
    ];
    let foreign_ignored: BTreeSet<String> = ["foreign".to_string()].into();
    let plan = plan_catalog(
        &[],
        &BTreeSet::new(),
        &foreign_ignored,
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        None,
        Utc::now(),
    );
    assert_eq!(ids(&plan), vec!["own"]);
}

#[test]
fn foreign_ignored_ids_pre_existing_rows_expire_on_complete_listings() {
    let listing = vec![entry("foreign", ("u", "billing.west", "/p"), t(5))];
    let rows = vec![row("r-foreign", "foreign", Some(t(5)))];
    let foreign_ignored: BTreeSet<String> = ["foreign".to_string()].into();
    let plan = plan_catalog(
        &rows,
        &BTreeSet::new(),
        &foreign_ignored,
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        None,
        Utc::now(),
    );
    assert!(plan.create.is_empty());
    assert_eq!(expired(&plan), vec!["r-foreign"]);
}

#[test]
fn foreign_ignored_rows_still_respect_the_general_absence_expiry_rule_under_truncation() {
    // The general absence-expiry rule (skipped under a truncated listing) must
    // still hold for a row whose snapshot doesn't appear in `listing` at all this
    // scan (e.g. it was already dropped by the mover's foreign-suffix prefilter
    // before `listing`/`foreign_ignored_ids` were even built) — a plain absence
    // case, unaffected by adding the new parameter.
    let rows = vec![row("r-gone", "gone", Some(t(10)))];
    let listing = vec![entry("still", ("u", "h", "/p"), t(5))];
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
    assert!(
        plan.expire.is_empty(),
        "absence expiry must be skipped under truncation"
    );
}

#[test]
fn foreign_ignored_entries_never_consume_the_per_identity_cap() {
    // Identity "a" has 3 eligible entries and cap=2; "a3" is foreign-ignored, so
    // it must not occupy a keep-slot — the two REMAINING entries both survive.
    let listing = vec![
        entry("a1", ("u", "a", "/p"), t(30)),
        entry("a2", ("u", "a", "/p"), t(20)),
        entry("a3", ("u", "a", "/p"), t(10)),
    ];
    let foreign_ignored: BTreeSet<String> = ["a3".to_string()].into();
    let retain = CatalogRetain {
        per_identity: Some(2),
        max_age_days: None,
    };
    let plan = plan_catalog(
        &[],
        &BTreeSet::new(),
        &foreign_ignored,
        &BTreeSet::new(),
        &listing,
        &ListingCoverage::Complete,
        Some(&retain),
        Utc::now(),
    );
    let mut got = ids(&plan);
    got.sort();
    assert_eq!(got, vec!["a1", "a2"]);
}

#[test]
fn fallback_placed_foreign_entries_still_consume_caps() {
    // A Fallback-placed foreign entry is NOT in foreign_ignored_ids (it
    // materializes), so it competes for the per-identity cap like any entry.
    let listing = vec![
        entry("a1", ("u", "a", "/p"), t(30)),
        entry("a2", ("u", "a", "/p"), t(20)),
        entry("a3", ("u", "a", "/p"), t(10)),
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
    assert_eq!(got, vec!["a2", "a3"]);
}
