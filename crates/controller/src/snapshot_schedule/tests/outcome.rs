//! #871: the schedule's per-slot run-outcome fold — slot grouping, the
//! monotonic fold into `status.lastCompletedRun` / `consecutiveFailures`, the
//! failed-history prune guard, and the fire status body. Readiness lives in
//! `outcome_readiness.rs`.

use super::*;
use crate::snapshot_schedule::outcome::*;
use kopiur_api::common::RunVerdict;
use kopiur_api::consts::SLOT_ANNOTATION;
use kopiur_api::snapshot::SnapshotTiming;
use kopiur_api::snapshot_schedule::{ScheduleRunOutcome, SnapshotScheduleStatus};

const SCHED: &str = "nightly";

/// A scheduled child of [`SCHED`] for `slot`, at `phase`, finished at `end`
/// (`None` = still running / no endTime). Named by the legacy deterministic
/// scheme plus `suffix`, and annotated with the slot.
fn kid(suffix: &str, slot: DateTime<Utc>, phase: SnapshotPhase, end: Option<&str>) -> Snapshot {
    let name = format!("{}{suffix}", scheduled_backup_name(SCHED, slot));
    let mut s = run_in_phase(&name, Some(phase), false);
    s.metadata.namespace = Some("apps".into());
    s.metadata.annotations = Some(BTreeMap::from([(
        SLOT_ANNOTATION.to_string(),
        slot.to_rfc3339(),
    )]));
    s.status.as_mut().unwrap().timing = end.map(|e| SnapshotTiming {
        end_time: Some(e.into()),
        ..Default::default()
    });
    s
}

fn t1() -> DateTime<Utc> {
    at(2026, 12, 1, 2, 0)
}
fn t2() -> DateTime<Utc> {
    at(2026, 12, 2, 2, 0)
}
fn t3() -> DateTime<Utc> {
    at(2026, 12, 3, 2, 0)
}

fn run(at_: DateTime<Utc>, verdict: RunVerdict, completed: &str) -> ScheduleRunOutcome {
    ScheduleRunOutcome {
        at: at_.to_rfc3339(),
        completed_at: completed.into(),
        verdict,
        succeeded: 0,
        failed: 1,
        failed_snapshots: vec![],
    }
}

/// The status a fold would leave behind (what the next pass reads).
fn status_after(fold: &ScheduleOutcomeFold) -> SnapshotScheduleStatus {
    SnapshotScheduleStatus {
        last_completed_run: fold.last_completed_run.clone(),
        consecutive_failures: Some(fold.consecutive_failures),
        last_successful_schedule: fold.last_successful_schedule.clone(),
        ..Default::default()
    }
}

#[test]
fn slot_of_prefers_annotation() {
    let mut s = kid("", t1(), SnapshotPhase::Running, None);
    s.metadata.annotations = Some(BTreeMap::from([(
        SLOT_ANNOTATION.to_string(),
        t3().to_rfc3339(),
    )]));
    assert_eq!(slot_of(&s, SCHED), Some(t3()));
}

#[test]
fn slot_of_parses_legacy_name_and_fanout_suffix() {
    let mut s = run_in_phase("nightly-20261201020000-pvc-data-ab12cd34", None, false);
    assert_eq!(slot_of(&s, SCHED), Some(t1()));
    s.metadata.name = Some("nightly-20261201020000".into());
    assert_eq!(slot_of(&s, SCHED), Some(t1()));
    // The multi-policy form `<schedule>-<policy>-<stamp>`.
    s.metadata.name = Some("nightly-pg-main-20261201020000".into());
    assert_eq!(slot_of(&s, SCHED), Some(t1()));
    // Not this schedule's name shape → no slot.
    s.metadata.name = Some("manual-20261201020000".into());
    assert_eq!(slot_of(&s, SCHED), None);
}

#[test]
fn completed_slots_skip_running_slot() {
    let kids = vec![
        kid(
            "",
            t1(),
            SnapshotPhase::Succeeded,
            Some("2026-12-01T02:10:00Z"),
        ),
        kid("", t2(), SnapshotPhase::Running, None),
    ];
    let latest = completed_slots_since(&kids, SCHED, None)
        .pop()
        .expect("T1 completed");
    assert_eq!(latest.at, t1());
    assert_eq!((latest.succeeded, latest.failed), (1, 0));
}

#[test]
fn fanout_slot_fails_if_any_child_failed() {
    let kids = vec![
        kid(
            "-pvc-a-1",
            t1(),
            SnapshotPhase::Succeeded,
            Some("2026-12-01T02:10:00Z"),
        ),
        kid(
            "-pvc-b-2",
            t1(),
            SnapshotPhase::Failed,
            Some("2026-12-01T02:20:00Z"),
        ),
        kid(
            "-pvc-c-3",
            t1(),
            SnapshotPhase::Succeeded,
            Some("2026-12-01T02:15:00Z"),
        ),
    ];
    let latest = completed_slots_since(&kids, SCHED, None).pop().unwrap();
    assert_eq!((latest.succeeded, latest.failed), (2, 1));
    assert_eq!(
        latest.failed_snapshots,
        vec!["nightly-20261201020000-pvc-b-2"]
    );
    assert_eq!(latest.completed_at, at(2026, 12, 1, 2, 20));
    let fold = fold_schedule_outcome(None, vec![latest]);
    let rec = fold.last_completed_run.unwrap();
    assert_eq!(rec.verdict, RunVerdict::Failed);
    assert_eq!(fold.consecutive_failures, 1);
}

#[test]
fn failed_snapshot_names_are_capped() {
    let kids: Vec<Snapshot> = (0..13)
        .map(|i| {
            kid(
                &format!("-pvc-{i:02}"),
                t1(),
                SnapshotPhase::Failed,
                Some("2026-12-01T02:10:00Z"),
            )
        })
        .collect();
    let latest = completed_slots_since(&kids, SCHED, None).pop().unwrap();
    assert_eq!(latest.failed, 13);
    assert_eq!(
        latest.failed_snapshots.len(),
        kopiur_api::snapshot_schedule::MAX_RECORDED_FAILED_SNAPSHOTS
    );
    let health = schedule_run_health(&fold_schedule_outcome(None, vec![latest]));
    assert!(health.detail.contains("and 3 more"), "{}", health.detail);
}

#[test]
fn unchanged_counts_as_success() {
    let kids = vec![kid(
        "",
        t1(),
        SnapshotPhase::Unchanged,
        Some("2026-12-01T02:10:00Z"),
    )];
    let fold = fold_schedule_outcome(None, completed_slots_since(&kids, SCHED, None));
    assert_eq!(
        fold.last_completed_run.unwrap().verdict,
        RunVerdict::Succeeded
    );
    assert_eq!(fold.consecutive_failures, 0);
}

#[test]
fn running_slot_keeps_previous_verdict() {
    let status = SnapshotScheduleStatus {
        last_completed_run: Some(run(t1(), RunVerdict::Failed, "2026-12-01T02:30:00Z")),
        consecutive_failures: Some(1),
        ..Default::default()
    };
    let kids = vec![
        kid(
            "-pvc-a-1",
            t2(),
            SnapshotPhase::Succeeded,
            Some("2026-12-02T02:10:00Z"),
        ),
        kid("-pvc-b-2", t2(), SnapshotPhase::Running, None),
    ];
    let fold = fold_schedule_outcome(Some(&status), completed_slots_since(&kids, SCHED, None));
    assert!(!fold.changed);
    assert_eq!(fold.last_completed_run.unwrap().verdict, RunVerdict::Failed);
    assert_eq!(fold.consecutive_failures, 1);
}

#[test]
fn streak_increments_per_newer_failed_slot_and_resets_on_success() {
    let f1 = fold_schedule_outcome(
        None,
        completed_slots_since(
            &[kid(
                "",
                t1(),
                SnapshotPhase::Failed,
                Some("2026-12-01T02:10:00Z"),
            )],
            SCHED,
            None,
        ),
    );
    assert!(f1.changed);
    assert_eq!(f1.consecutive_failures, 1);
    let f2 = fold_schedule_outcome(
        Some(&status_after(&f1)),
        completed_slots_since(
            &[kid(
                "",
                t2(),
                SnapshotPhase::Failed,
                Some("2026-12-02T02:10:00Z"),
            )],
            SCHED,
            None,
        ),
    );
    assert_eq!(f2.consecutive_failures, 2);
    let f3 = fold_schedule_outcome(
        Some(&status_after(&f2)),
        completed_slots_since(
            &[kid(
                "",
                t3(),
                SnapshotPhase::Succeeded,
                Some("2026-12-03T02:10:00Z"),
            )],
            SCHED,
            None,
        ),
    );
    assert_eq!(f3.consecutive_failures, 0);
    assert_eq!(
        f3.last_successful_schedule.and_then(|r| r.at),
        Some(t3().to_rfc3339())
    );
}

#[test]
fn fold_is_monotonic_against_older_slot() {
    let status = SnapshotScheduleStatus {
        last_completed_run: Some(run(t2(), RunVerdict::Succeeded, "2026-12-02T02:10:00Z")),
        consecutive_failures: Some(0),
        ..Default::default()
    };
    let kids = vec![kid(
        "",
        t1(),
        SnapshotPhase::Failed,
        Some("2026-12-02T05:00:00Z"),
    )];
    let fold = fold_schedule_outcome(Some(&status), completed_slots_since(&kids, SCHED, None));
    assert!(!fold.changed);
    assert_eq!(fold.last_completed_run, status.last_completed_run);
    assert_eq!(fold.consecutive_failures, 0);
}

#[test]
fn failed_child_not_pruned_until_folded() {
    let folded = run(t1(), RunVerdict::Failed, "2026-12-01T02:30:00Z");
    let guard = schedule_folded_through(Some(&folded), SCHED);
    // Finished AFTER the recorded completedAt (a newer, not-yet-folded slot).
    let late = kid(
        "",
        t2(),
        SnapshotPhase::Failed,
        Some("2026-12-02T02:10:00Z"),
    );
    // Folded: its slot and terminal time are both covered by lastCompletedRun.
    let early = kid(
        "",
        t1(),
        SnapshotPhase::Failed,
        Some("2026-12-01T02:30:00Z"),
    );
    let rows = [late, early];
    assert_eq!(
        failed_snapshots_to_prune(&rows, 0, &guard),
        vec!["nightly-20261201020000"]
    );
    // Nothing folded yet → nothing Failed is pruned.
    let none = schedule_folded_through(None, SCHED);
    assert!(failed_snapshots_to_prune(&rows, 0, &none).is_empty());
}

#[test]
fn fire_patch_no_longer_hardcodes_zero_streak() {
    let status = SnapshotScheduleStatus {
        last_completed_run: Some(run(t1(), RunVerdict::Failed, "2026-12-01T02:30:00Z")),
        consecutive_failures: Some(2),
        ..Default::default()
    };
    let kids = vec![kid(
        "",
        t2(),
        SnapshotPhase::Failed,
        Some("2026-12-02T02:10:00Z"),
    )];
    let fold = fold_schedule_outcome(Some(&status), completed_slots_since(&kids, SCHED, None));
    let body = with_outcome(
        fired_status_body(t3(), None, serde_json::json!({ "at": "x" })),
        &fold,
    );
    assert_eq!(body["consecutiveFailures"], 3);
    assert_eq!(body["lastCompletedRun"]["verdict"], "Failed");
    assert_eq!(body["lastCompletedRun"]["at"], t2().to_rfc3339());
}

#[test]
fn success_clears_recorded_failed_snapshots_in_merge_patch() {
    let kids = vec![kid(
        "",
        t1(),
        SnapshotPhase::Succeeded,
        Some("2026-12-01T02:10:00Z"),
    )];
    let fold = fold_schedule_outcome(None, completed_slots_since(&kids, SCHED, None));
    let body = with_outcome(serde_json::json!({}), &fold);
    // An explicit null, so a merge patch clears the previous run's names.
    assert!(
        body["lastCompletedRun"]
            .as_object()
            .unwrap()
            .get("failedSnapshots")
            .is_some_and(serde_json::Value::is_null)
    );
}

/// #871 fix round 1: every slot finishing between two reconciles counts.
#[test]
fn two_failed_slots_in_one_pass_count_two() {
    let kids = vec![
        kid(
            "",
            t1(),
            SnapshotPhase::Failed,
            Some("2026-12-01T02:10:00Z"),
        ),
        kid(
            "",
            t2(),
            SnapshotPhase::Failed,
            Some("2026-12-02T02:10:00Z"),
        ),
    ];
    let slots = completed_slots_since(&kids, SCHED, None);
    assert_eq!(
        slots.iter().map(|s| s.at).collect::<Vec<_>>(),
        vec![t1(), t2()]
    );
    let fold = fold_schedule_outcome(None, slots);
    assert_eq!(fold.consecutive_failures, 2);
    assert_eq!(fold.last_completed_run.unwrap().at, t2().to_rfc3339());
}

/// Pre-fix the fold saw only T2 and recorded streak 2 + 1 = 3; the true
/// streak after a success then a failure is 1.
#[test]
fn success_then_failure_in_one_pass_streak_is_one() {
    let status = SnapshotScheduleStatus {
        consecutive_failures: Some(2),
        ..Default::default()
    };
    let kids = vec![
        kid(
            "",
            t1(),
            SnapshotPhase::Succeeded,
            Some("2026-12-01T02:10:00Z"),
        ),
        kid(
            "",
            t2(),
            SnapshotPhase::Failed,
            Some("2026-12-02T02:10:00Z"),
        ),
    ];
    let fold = fold_schedule_outcome(Some(&status), completed_slots_since(&kids, SCHED, None));
    assert_eq!(fold.consecutive_failures, 1);
    assert_eq!(fold.last_completed_run.unwrap().verdict, RunVerdict::Failed);
    assert_eq!(
        fold.last_successful_schedule.and_then(|r| r.at),
        Some(t1().to_rfc3339())
    );
}

/// A slot finishing AFTER a newer slot was folded is superseded: never folded
/// (no out-of-order streak rewrite), and its Failed child is kept until a
/// later fold's `completedAt` passes its terminal time — then prunable.
#[test]
fn late_older_slot_is_superseded_then_prunable() {
    let status = SnapshotScheduleStatus {
        last_completed_run: Some(run(t2(), RunVerdict::Succeeded, "2026-12-02T02:10:00Z")),
        consecutive_failures: Some(0),
        ..Default::default()
    };
    let late = kid(
        "",
        t1(),
        SnapshotPhase::Failed,
        Some("2026-12-02T05:00:00Z"),
    );
    let rows = [late];
    let after = recorded_run_at(Some(&status));
    assert!(completed_slots_since(&rows, SCHED, after).is_empty());
    let fold = fold_schedule_outcome(Some(&status), completed_slots_since(&rows, SCHED, after));
    assert!(!fold.changed);
    assert_eq!(fold.consecutive_failures, 0);
    let guard = schedule_folded_through(status.last_completed_run.as_ref(), SCHED);
    assert!(
        failed_snapshots_to_prune(&rows, 0, &guard).is_empty(),
        "kept for now"
    );
    let later = run(t3(), RunVerdict::Succeeded, "2026-12-03T02:10:00Z");
    let guard = schedule_folded_through(Some(&later), SCHED);
    assert_eq!(
        failed_snapshots_to_prune(&rows, 0, &guard),
        vec!["nightly-20261201020000"]
    );
}
