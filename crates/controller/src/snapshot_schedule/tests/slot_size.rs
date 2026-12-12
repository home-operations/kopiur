//! #871 D11: a firing interrupted by `concurrencyPolicy: Replace` (some of its
//! Snapshots deleted before they finished) must not fold as a success just
//! because the ones that remain succeeded. Each child carries its policy's
//! minted count for the slot; fewer finished children than that is a failed
//! firing. Children without the annotation (older operators) keep the old
//! behaviour.

use super::*;
use crate::snapshot_schedule::fire::slot_annotations;
use crate::snapshot_schedule::outcome::*;
use kopiur_api::consts::{SLOT_ANNOTATION, SLOT_SIZE_ANNOTATION};

const SCHED: &str = "nightly";

fn slot() -> DateTime<Utc> {
    at(2026, 12, 1, 2, 0)
}

fn kid(suffix: &str, phase: SnapshotPhase, size: Option<usize>) -> Snapshot {
    let mut s = run_in_phase(
        &format!("nightly-20261201020000-{suffix}"),
        Some(phase),
        false,
    );
    s.spec.policy_ref = serde_json::from_value(serde_json::json!({ "name": "pg" })).ok();
    s.metadata.annotations = Some(match size {
        Some(n) => slot_annotations(slot(), n),
        None => BTreeMap::from([(SLOT_ANNOTATION.to_string(), slot().to_rfc3339())]),
    });
    s
}

#[test]
fn the_mint_stamps_slot_and_size() {
    let a = slot_annotations(slot(), 3);
    assert_eq!(a.get(SLOT_ANNOTATION), Some(&slot().to_rfc3339()));
    assert_eq!(a.get(SLOT_SIZE_ANNOTATION).map(String::as_str), Some("3"));
}

#[test]
fn a_replace_interrupted_slot_with_only_successes_left_is_failed() {
    // Three minted; one was deleted by Replace before it finished.
    let kids = vec![
        kid("a", SnapshotPhase::Succeeded, Some(3)),
        kid("b", SnapshotPhase::Succeeded, Some(3)),
    ];
    let slots = completed_slots_since(&kids, SCHED, None);
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].succeeded, 2);
    assert_eq!(slots[0].failed, 1, "the vanished child counts as failed");
    let fold = fold_schedule_outcome(None, slots);
    assert_eq!(
        fold.last_completed_run.expect("folded").verdict,
        kopiur_api::common::RunVerdict::Failed
    );
}

#[test]
fn a_whole_slot_succeeds_and_legacy_children_keep_the_old_rule() {
    let full = vec![
        kid("a", SnapshotPhase::Succeeded, Some(2)),
        kid("b", SnapshotPhase::Unchanged, Some(2)),
    ];
    let slots = completed_slots_since(&full, SCHED, None);
    assert_eq!((slots[0].succeeded, slots[0].failed), (2, 0));
    // No size annotation: judged by what is present, as before.
    let legacy = vec![kid("a", SnapshotPhase::Succeeded, None)];
    let slots = completed_slots_since(&legacy, SCHED, None);
    assert_eq!((slots[0].succeeded, slots[0].failed), (1, 0));
}
