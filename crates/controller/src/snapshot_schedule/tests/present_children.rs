//! #871 (PR #876 review): a firing is judged by the children that EXIST when it
//! completes. GFS retention can prune a SUCCESSFUL scheduled child before the
//! rest of its firing finishes; counting that child as missing-therefore-failed
//! (the removed `slot-size` mechanism) failed a firing whose every run
//! succeeded. A `slot-size` annotation left on children minted by that build
//! is ignored.

use super::*;
use crate::snapshot_schedule::fire::slot_annotations;
use crate::snapshot_schedule::outcome::*;
use kopiur_api::consts::SLOT_ANNOTATION;

const SCHED: &str = "nightly";

/// The annotation the removed mechanism stamped; children minted by that
/// build still carry it.
const LEGACY_SLOT_SIZE: &str = "kopiur.home-operations.com/slot-size";

fn slot() -> DateTime<Utc> {
    at(2026, 12, 1, 2, 0)
}

/// A child of the `pg` policy's selector firing, minted by the slot-size build
/// (`slot-size: 2`, the firing's A+B fan-out width).
fn legacy_kid(suffix: &str, phase: SnapshotPhase) -> Snapshot {
    let mut s = run_in_phase(
        &format!("nightly-20261201020000-{suffix}"),
        Some(phase),
        false,
    );
    s.spec.policy_ref = serde_json::from_value(serde_json::json!({ "name": "pg" })).ok();
    let mut annotations = slot_annotations(slot());
    annotations.insert(LEGACY_SLOT_SIZE.to_string(), "2".to_string());
    s.metadata.annotations = Some(annotations);
    s
}

#[test]
fn gfs_pruned_success_does_not_fail_the_firing() {
    // Selector firing A+B. A succeeded, then a newer manual success of A plus
    // `keepLatest: 1` let GFS prune A's scheduled child. B then succeeds: the
    // firing's every run succeeded, so the firing did.
    let kids = vec![legacy_kid("b", SnapshotPhase::Succeeded)];
    let slots = completed_slots_since(&kids, SCHED, None);
    assert_eq!(slots.len(), 1);
    assert_eq!((slots[0].succeeded, slots[0].failed), (1, 0));
    let fold = fold_schedule_outcome(None, slots);
    assert_eq!(
        fold.last_completed_run.expect("folded").verdict,
        kopiur_api::common::RunVerdict::Succeeded
    );
    assert_eq!(fold.consecutive_failures, 0);
}

#[test]
fn the_mint_stamps_only_the_slot() {
    let a = slot_annotations(slot());
    assert_eq!(a.get(SLOT_ANNOTATION), Some(&slot().to_rfc3339()));
    assert_eq!(a.len(), 1, "no fan-out width is recorded: {a:?}");
}

#[test]
fn a_present_failure_still_fails_the_firing() {
    let kids = vec![
        legacy_kid("a", SnapshotPhase::Succeeded),
        legacy_kid("b", SnapshotPhase::Failed),
    ];
    let slots = completed_slots_since(&kids, SCHED, None);
    assert_eq!((slots[0].succeeded, slots[0].failed), (1, 1));
    let fold = fold_schedule_outcome(None, slots);
    assert_eq!(
        fold.last_completed_run.expect("folded").verdict,
        kopiur_api::common::RunVerdict::Failed
    );
}
