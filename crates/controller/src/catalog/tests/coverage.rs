use super::*;
use kopiur_api::repository::CatalogVisibility;
use kopiur_mover::digest::{DIGEST_BUDGET_BYTES, DigestAlgo, ListedIds, SnapshotIdDigest};

fn window(ids: &[&str]) -> Vec<SnapshotListEntry> {
    ids.iter()
        .map(|id| entry(id, ("u", "h", "/p"), t(5)))
        .collect()
}

fn digest(ids: &[&str]) -> SnapshotIdDigest {
    SnapshotIdDigest::build(ids.iter().copied(), 42, DIGEST_BUDGET_BYTES).unwrap()
}

fn result(
    count: Option<i64>,
    returned: &[&str],
    truncated: bool,
    dropped: i64,
    listed: Option<ListedIds>,
    logical_bytes: Option<i64>,
) -> BootstrapResult {
    BootstrapResult::ready(
        false,
        None,
        count,
        window(returned),
        truncated,
        dropped,
        None,
    )
    .with_catalog_membership(listed, logical_bytes)
}

const ALL: [&str; 5] = ["a", "b", "c", "d", "e"];

fn is_invalid(c: &ListingCoverage) -> bool {
    matches!(
        c,
        ListingCoverage::Partial {
            reason: PartialReason::Invalid(_)
        }
    )
}

#[test]
fn an_untruncated_listing_is_complete_digest_or_not() {
    let r = result(Some(2), &["a", "b"], false, 0, None, None);
    assert_eq!(
        coverage_for(CatalogVisibility::Full, &r),
        ListingCoverage::Complete
    );
    let r = result(
        Some(2),
        &["a", "b"],
        false,
        0,
        Some(ListedIds::Invalid("junk".into())),
        Some(1),
    );
    assert_eq!(
        coverage_for(CatalogVisibility::Full, &r),
        ListingCoverage::Complete
    );
}

#[test]
fn truncated_without_a_digest_is_partial_with_the_right_reason() {
    // Old movers never set logicalBytes (nor the digest).
    let r = result(Some(5), &["a"], true, 0, None, None);
    assert_eq!(
        coverage_for(CatalogVisibility::Full, &r),
        ListingCoverage::Partial {
            reason: PartialReason::MoverTooOld
        }
    );
    // A new mover always ships the digest unless it exceeded the budget.
    let r = result(Some(5), &["a"], true, 0, None, Some(10));
    assert_eq!(
        coverage_for(CatalogVisibility::Full, &r),
        ListingCoverage::Partial {
            reason: PartialReason::OverDigestBudget
        }
    );
}

#[test]
fn a_valid_digest_over_a_truncated_window_is_capped() {
    let r = result(
        Some(5),
        &["a", "b"],
        true,
        0,
        Some(ListedIds::Digest(digest(&ALL))),
        Some(1),
    );
    let c = coverage_for(CatalogVisibility::Full, &r);
    let ListingCoverage::Capped { present } = &c else {
        panic!("expected Capped, got {c:?}");
    };
    assert!(ALL.iter().all(|id| present.contains(id)));
    assert!(!present.contains("gone"));
    assert_eq!(
        c.as_status(),
        kopiur_api::repository::CatalogCoverage::Capped
    );
}

#[test]
fn a_size_trimmed_sub_cap_result_is_capped() {
    // The result-size budget trimmed the window to a handful of entries
    // (well under the cap) but still flagged it truncated.
    let r = result(
        Some(5),
        &["a"],
        true,
        0,
        Some(ListedIds::Digest(digest(&ALL))),
        Some(1),
    );
    assert!(matches!(
        coverage_for(CatalogVisibility::Full, &r),
        ListingCoverage::Capped { .. }
    ));
}

#[test]
fn the_count_cross_check_accounts_for_the_foreign_prefilter() {
    // 7 in the repository, 2 dropped by the mover's foreign prefilter,
    // the digest covers the 5 that remained.
    let r = result(
        Some(7),
        &["a", "b"],
        true,
        2,
        Some(ListedIds::Digest(digest(&ALL))),
        Some(1),
    );
    assert!(matches!(
        coverage_for(CatalogVisibility::Full, &r),
        ListingCoverage::Capped { .. }
    ));
}

#[test]
fn every_untrustworthy_digest_is_partial_invalid() {
    let with = |count: Option<i64>, returned: &[&str], d: ListedIds| {
        coverage_for(
            CatalogVisibility::Full,
            &result(count, returned, true, 0, Some(d), Some(1)),
        )
    };
    let good = digest(&ALL);

    // Count mismatch against the listing's own count.
    assert!(is_invalid(&with(
        Some(6),
        &["a"],
        ListedIds::Digest(good.clone())
    )));
    // snapshot_count missing on a listing run can't be cross-checked.
    assert!(is_invalid(&with(
        None,
        &["a"],
        ListedIds::Digest(good.clone())
    )));
    // A returned entry the digest doesn't contain.
    assert!(is_invalid(&with(
        Some(5),
        &["a", "zzz"],
        ListedIds::Digest(good.clone())
    )));
    // Bad width.
    let mut d = good.clone();
    d.width = 5;
    assert!(is_invalid(&with(Some(5), &["a"], ListedIds::Digest(d))));
    // Unknown algorithm.
    let mut d = good.clone();
    d.algo = DigestAlgo::Unknown("xxh3-v9".into());
    assert!(is_invalid(&with(Some(5), &["a"], ListedIds::Digest(d))));
    // Garbage in the field.
    assert!(is_invalid(&with(
        Some(5),
        &["a"],
        ListedIds::Invalid("not a digest".into())
    )));
}

#[test]
fn an_unsorted_digest_is_partial_invalid() {
    // Two single-id digests at width 6 encode to 8 base64 chars with no
    // padding, so concatenating them is a valid 2-id encoding — in one
    // of the two orders it is unsorted.
    let one = |id: &str| SnapshotIdDigest::build([id], 42, 8).unwrap();
    let (x, y) = (one("a"), one("b"));
    assert_eq!(x.width, 6);
    let orders = [
        format!("{}{}", x.hashes, y.hashes),
        format!("{}{}", y.hashes, x.hashes),
    ];
    let unsorted = orders
        .into_iter()
        .map(|hashes| SnapshotIdDigest {
            count: 2,
            hashes,
            ..x.clone()
        })
        .find(|d| d.decode().is_err())
        .expect("one of the two orders is unsorted");
    let c = coverage_for(
        CatalogVisibility::Full,
        &result(
            Some(2),
            &["a"],
            true,
            0,
            Some(ListedIds::Digest(unsorted)),
            Some(1),
        ),
    );
    assert!(is_invalid(&c), "{c:?}");
}

/// A kopia server hides what the login may not see, so no listing from one is complete,
/// not even one that names every row: absence never expires a row there.
#[test]
fn a_listing_from_a_kopia_server_never_speaks_for_what_it_leaves_out() {
    let d = ListedIds::Digest(digest(&["a"]));
    for r in [
        result(Some(1), &["a"], false, 0, None, None),
        result(Some(1), &["a"], true, 0, Some(d), Some(1)),
        result(Some(9), &["a"], true, 0, None, None),
    ] {
        let coverage = coverage_for(CatalogVisibility::AclScoped, &r);
        assert_eq!(
            coverage,
            ListingCoverage::Partial {
                reason: PartialReason::AclScoped
            }
        );
        let gone = row("gone", "old", Some(t(1)));
        let listing = window(&["a"]);
        let plan = plan_catalog(
            &[gone],
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &listing,
            &coverage,
            None,
            Utc::now(),
        );
        assert_eq!(plan.expire, vec![], "a row that may only be hidden");
    }
    assert!(partial_remedy(&PartialReason::AclScoped).contains("none needed"));
}
