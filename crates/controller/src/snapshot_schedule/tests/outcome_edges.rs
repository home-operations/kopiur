//! #871 review follow-ups: a policy name containing a 14-digit segment must
//! not be read as the slot stamp (D9), and an unparsable recorded
//! `lastCompletedRun.at` folds only the newest completed slot instead of
//! replaying every slot into the streak (D10). Also: a slot whose fire has not
//! fully landed is never folded from the children applied so far.

use super::*;
use crate::snapshot_schedule::outcome::*;
use kopiur_api::common::RunVerdict;
use kopiur_api::snapshot::SnapshotTiming;
use kopiur_api::snapshot_schedule::{ScheduleRef, ScheduleRunOutcome, SnapshotScheduleStatus};

const SCHED: &str = "nightly";

fn legacy_kid(name: &str, policy: &str, phase: SnapshotPhase) -> Snapshot {
    let mut s = run_in_phase(name, Some(phase), false);
    s.spec.policy_ref = serde_json::from_value(serde_json::json!({ "name": policy })).ok();
    s.status.as_mut().unwrap().timing = Some(SnapshotTiming {
        end_time: Some("2026-12-04T00:00:00Z".into()),
        ..Default::default()
    });
    s
}

#[test]
fn digits_in_the_policy_name_are_not_the_slot_stamp() {
    let s = legacy_kid(
        "nightly-app-20240101000000-20261201020000",
        "app-20240101000000",
        SnapshotPhase::Succeeded,
    );
    assert_eq!(slot_of(&s, SCHED), Some(at(2026, 12, 1, 2, 0)));
    // With the stamp followed by a fan-out suffix too.
    let s = legacy_kid(
        "nightly-app-20240101000000-20261201020000-pvc-data-ab12cd34",
        "app-20240101000000",
        SnapshotPhase::Succeeded,
    );
    assert_eq!(slot_of(&s, SCHED), Some(at(2026, 12, 1, 2, 0)));
}

#[test]
fn unparsable_recorded_at_folds_only_the_newest_slot() {
    let kids = vec![
        legacy_kid("nightly-20261201020000", "pg", SnapshotPhase::Failed),
        legacy_kid("nightly-20261202020000", "pg", SnapshotPhase::Failed),
        legacy_kid("nightly-20261203020000", "pg", SnapshotPhase::Failed),
    ];
    let status = SnapshotScheduleStatus {
        last_completed_run: Some(ScheduleRunOutcome {
            at: "not-a-timestamp".into(),
            completed_at: "x".into(),
            verdict: RunVerdict::Failed,
            succeeded: 0,
            failed: 1,
            failed_snapshots: vec![],
        }),
        consecutive_failures: Some(4),
        ..Default::default()
    };
    let slots = completed_slots_since(&kids, SCHED, recorded_run_at(Some(&status)));
    assert_eq!(slots.len(), 3);
    let fold = fold_schedule_outcome(Some(&status), slots);
    // One slot folded on top of the recorded streak, not three.
    assert_eq!(fold.consecutive_failures, 5);
    assert_eq!(
        fold.last_completed_run.expect("folded").at,
        at(2026, 12, 3, 2, 0).to_rfc3339()
    );
}

/// The fan-out children `names` of the 2026-12-02 02:00 slot, each at `phase`.
fn fanout(names: &[&str], phase: SnapshotPhase) -> Vec<Snapshot> {
    names
        .iter()
        .map(|n| {
            let name = format!("nightly-20261202020000-pvc-{n}");
            legacy_kid(&name, "pg", phase.clone())
        })
        .collect()
}

fn slot_ref(at_: DateTime<Utc>) -> Option<ScheduleRef> {
    Some(ScheduleRef {
        at: Some(at_.to_rfc3339()),
        ..Default::default()
    })
}

/// A fan-out fire that only partly applied (2 of 5 children, then an apiserver
/// error) leaves the slot still pinned as `nextSchedule` with `lastSchedule`
/// behind it. The 2 children failing fast must NOT complete the slot: the
/// retry mints the other 3, and a slot is folded exactly once.
#[test]
fn a_partly_fired_slot_is_not_folded_until_its_fire_lands() {
    let slot = at(2026, 12, 2, 2, 0);
    let mid_fire = SnapshotScheduleStatus {
        last_schedule: slot_ref(at(2026, 12, 1, 2, 0)),
        next_schedule: slot_ref(slot),
        ..Default::default()
    };
    let early = fanout(&["a", "b"], SnapshotPhase::Failed);
    assert!(
        foldable_slots(&early, SCHED, Some(&mid_fire)).is_empty(),
        "the slot is still mid-fire: its 2 applied children are not the whole firing"
    );
    let fold = fold_schedule_outcome(
        Some(&mid_fire),
        foldable_slots(&early, SCHED, Some(&mid_fire)),
    );
    assert!(!fold.changed);
    assert_eq!(fold.consecutive_failures, 0);

    // The retry applied the rest and recorded the fire: all 5 are judged.
    let landed = SnapshotScheduleStatus {
        last_schedule: slot_ref(slot),
        next_schedule: slot_ref(at(2026, 12, 3, 2, 0)),
        ..Default::default()
    };
    let mut all = early;
    all.extend(fanout(&["c", "d", "e"], SnapshotPhase::Succeeded));
    let slots = foldable_slots(&all, SCHED, Some(&landed));
    assert_eq!(slots.len(), 1);
    assert_eq!((slots[0].succeeded, slots[0].failed), (3, 2));
}

/// The mirror case: 2 early successes must not record the slot `Succeeded`
/// (and reset the streak) while the rest of the fan-out is still to be minted.
#[test]
fn early_successes_of_a_partly_fired_slot_do_not_reset_the_streak() {
    let mid_fire = SnapshotScheduleStatus {
        next_schedule: slot_ref(at(2026, 12, 2, 2, 0)),
        consecutive_failures: Some(2),
        ..Default::default()
    };
    let early = fanout(&["a", "b"], SnapshotPhase::Succeeded);
    let fold = fold_schedule_outcome(
        Some(&mid_fire),
        foldable_slots(&early, SCHED, Some(&mid_fire)),
    );
    assert!(!fold.changed);
    assert_eq!(fold.consecutive_failures, 2);
}

/// A partly fired slot that is then abandoned (expired past
/// `startingDeadlineSeconds`, or re-pinned by a cron edit) will never get its
/// missing children, so once the pin has moved past it the children that exist
/// are the whole firing and it is folded.
#[test]
fn an_abandoned_partly_fired_slot_is_folded_once_the_pin_moves_on() {
    let abandoned = SnapshotScheduleStatus {
        last_schedule: slot_ref(at(2026, 12, 1, 2, 0)),
        next_schedule: slot_ref(at(2026, 12, 3, 2, 0)),
        ..Default::default()
    };
    let early = fanout(&["a", "b"], SnapshotPhase::Failed);
    let slots = foldable_slots(&early, SCHED, Some(&abandoned));
    assert_eq!(slots.len(), 1);
    assert_eq!((slots[0].succeeded, slots[0].failed), (0, 2));
}
