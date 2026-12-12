//! #871 fix round 1: the failed-history prune guard stays BOUNDED — removed
//! cells, the underivable `#` cell and a stalled policy fold can no longer pin
//! `Failed` rows forever — and the fold's `(time, name)` pair watermark folds
//! same-second siblings instead of dropping one.

use super::run_outcome::{
    cell, failed, keys, ok, on_pvc, pvc_key, selector_policy, single_policy, t, with_cells,
};
use super::*;
use crate::snapshot_policy::prune_guard::policy_cells_folded_through;
use crate::snapshot_policy::run_outcome::*;
use kopiur_api::common::{CountedRuns, RunVerdict};

const LIMIT: u32 = 10;
/// Disables the (iv) defence cap so a test isolates rules (i)-(iii).
const NO_CAP: u32 = u32::MAX;

fn folded_at(mut p: SnapshotPolicy, at: DateTime<Utc>) -> SnapshotPolicy {
    let st = p.status.get_or_insert_with(Default::default);
    st.run_outcome
        .get_or_insert_with(Default::default)
        .folded_at = Some(at.to_rfc3339());
    p
}

/// `n` Failed scheduled runs of one cell, `prefix0` oldest.
fn failures(prefix: &str, n: u32, pvc: Option<&str>) -> Vec<Snapshot> {
    (0..n)
        .map(|i| {
            let r = failed(&format!("{prefix}{i:02}"), t(i));
            match pvc {
                Some(p) => on_pvc(r, p),
                None => r,
            }
        })
        .collect()
}

#[test]
fn removed_cell_failed_children_prunable_after_decided_fold() {
    // The decided fold at t(5) kept only cell `a`: `gone` was deselected.
    let p = folded_at(
        with_cells(
            selector_policy(),
            &[cell(&pvc_key("a"), RunVerdict::Succeeded, t(1), 0, "a-1")],
        ),
        t(5),
    );
    let old = on_pvc(failed("gone-old", t(3)), "gone");
    let rows = vec![old.clone()];
    let guard = policy_cells_folded_through(Some(&p), &rows, NO_CAP);
    assert!(
        guard(&old),
        "a decided fold after it finished found its cell gone"
    );
    // A recorded cell is judged by its own watermark, never by foldedAt.
    let a_late = on_pvc(failed("a-late", t(3)), "a");
    assert!(!guard(&a_late), "cell a has not recorded a-late");
}

#[test]
fn new_cell_first_failure_not_pruned_before_fold() {
    let p = folded_at(
        with_cells(
            selector_policy(),
            &[cell(&pvc_key("a"), RunVerdict::Succeeded, t(1), 0, "a-1")],
        ),
        t(2),
    );
    let first = on_pvc(failed("b-first", t(3)), "b");
    let rows = vec![first.clone()];
    let guard = policy_cells_folded_through(Some(&p), &rows, NO_CAP);
    assert!(
        !guard(&first),
        "foldedAt predates it: no fold has seen it yet"
    );
}

#[test]
fn sentinel_cell_rows_prunable() {
    // A selector policy's child with no source pin: underivable cell.
    let p = selector_policy();
    let unpinned = failed("legacy", t(3));
    assert_eq!(cell_key_of(&p, &unpinned), "#");
    let rows = vec![unpinned.clone()];
    assert!(policy_cells_folded_through(Some(&p), &rows, NO_CAP)(
        &unpinned
    ));
    // An undecided pass never invents a phantom `#` cell for it.
    let fold = fold_policy_runs(&p, &rows, None, t(9));
    assert!(fold.cells.iter().all(|c| c.key != "#"), "{:?}", fold.cells);
    // A multi-repo child with no repository pin is underivable too.
    let mut multi = single_policy();
    multi.spec.repositories = vec![multi.spec.repository.take().unwrap(), rref("r2")];
    assert_eq!(cell_key_of(&multi, &failed("x", t(1))), "#");
}

#[test]
fn multi_repo_pinned_cell_key_is_the_repository_key() {
    let mut multi = single_policy();
    multi.spec.repositories = vec![multi.spec.repository.take().unwrap(), rref("r2")];
    let mut child = failed("x", t(1));
    child.spec.repository = Some(rref("r2"));
    assert_eq!(
        cell_key_of(&multi, &child),
        kopiur_api::common::repo_key(&rref("r2"), "ns")
    );
}

#[test]
fn cap_bounds_rows_when_policy_fold_stalled() {
    // The fold has recorded nothing (stalled); 12 failures of one cell.
    let p = single_policy();
    let rows = failures("m", 12, None);
    let guard = policy_cells_folded_through(Some(&p), &rows, LIMIT);
    let mut pruned = crate::snapshot_schedule::failed_rows_to_prune(rows.iter(), LIMIT, &guard);
    pruned.sort();
    assert_eq!(
        pruned,
        vec!["m00", "m01"],
        "rows per cell stay at the limit"
    );
    // Per CELL, not per repository bucket: two cells of 6 never reach it.
    let p = selector_policy();
    let mut rows = failures("a", 6, Some("a"));
    rows.extend(failures("b", 6, Some("b")));
    let guard = policy_cells_folded_through(Some(&p), &rows, LIMIT);
    assert!(crate::snapshot_schedule::failed_rows_to_prune(rows.iter(), LIMIT, &guard).is_empty());
}

#[test]
fn unreadable_policy_still_bounded_by_cap() {
    let rows = failures("m", 12, None);
    let guard = policy_cells_folded_through(None, &rows, LIMIT);
    assert!(
        guard(&rows[0]) && guard(&rows[1]),
        "11 and 10 newer failures"
    );
    assert!(!guard(&rows[2]), "only 9 newer: fail closed");
    // The proxy cell is per source target: other PVCs' failures don't count.
    let mut mixed = failures("a", 1, Some("a"));
    mixed.extend(failures("b", 11, Some("b")));
    let guard = policy_cells_folded_through(None, &mixed, LIMIT);
    assert!(!guard(&mixed[0]));
}

#[test]
fn same_second_tie_folds_both_and_failure_wins_if_newest_by_name() {
    let p = single_policy();
    let children = [ok("a-ok", t(1)), failed("b-fail", t(1))];
    let (cells, _) = fold_cells(&p, &[], &children, CountedRuns::All, &keys(&[""]));
    assert_eq!(cells[0].verdict, RunVerdict::Failed);
    assert_eq!(cells[0].snapshot, "b-fail");
    assert_eq!(cells[0].consecutive_failures, 1);
    // A cell recorded through `a-ok` only (the old time-only watermark) has
    // NOT folded its same-second sibling: the guard keeps it, the fold takes it.
    let prev = [cell("", RunVerdict::Succeeded, t(1), 0, "a-ok")];
    let p = with_cells(single_policy(), &prev);
    let rows = children.to_vec();
    assert!(!policy_cells_folded_through(Some(&p), &rows, NO_CAP)(
        &rows[1]
    ));
    assert!(policy_cells_folded_through(Some(&p), &rows, NO_CAP)(
        &rows[0]
    ));
    let (cells, changed) = fold_cells(&p, &prev, &children, CountedRuns::All, &keys(&[""]));
    assert!(changed);
    assert_eq!(cells[0].snapshot, "b-fail");
}

#[test]
fn decided_pass_stamps_folded_at_once_then_stays_quiet() {
    let p = single_policy();
    let rows = vec![failed("f", t(3))];
    let live = keys(&[""]);
    let first = fold_policy_runs(&p, &rows, Some(&live), t(4));
    assert_eq!(first.folded_at, Some(t(4).to_rfc3339()));
    let p = folded_at(with_cells(single_policy(), &first.cells), t(4));
    let steady = fold_policy_runs(&p, &rows, Some(&live), t(8));
    assert_eq!(
        steady.folded_at,
        Some(t(4).to_rfc3339()),
        "nothing newer: unchanged"
    );
    // A child stamped ahead of this clock: foldedAt covers it, no churn.
    let ahead = vec![failed("g", t(9))];
    let stamped = fold_policy_runs(&p, &ahead, Some(&live), t(8));
    assert_eq!(stamped.folded_at, Some(t(9).to_rfc3339()));
    // No children at all: nothing to stamp.
    assert_eq!(
        fold_policy_runs(&single_policy(), &[], Some(&live), t(8)).folded_at,
        None
    );
}
