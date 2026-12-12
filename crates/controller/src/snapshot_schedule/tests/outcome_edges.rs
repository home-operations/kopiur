//! #871 review follow-ups: a policy name containing a 14-digit segment must
//! not be read as the slot stamp (D9), and an unparsable recorded
//! `lastCompletedRun.at` folds only the newest completed slot instead of
//! replaying every slot into the streak (D10).

use super::*;
use crate::snapshot_schedule::outcome::*;
use kopiur_api::common::RunVerdict;
use kopiur_api::snapshot::SnapshotTiming;
use kopiur_api::snapshot_schedule::{ScheduleRunOutcome, SnapshotScheduleStatus};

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
