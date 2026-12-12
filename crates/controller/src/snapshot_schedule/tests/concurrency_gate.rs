use super::*;

#[test]
fn classify_active_runs_matches_the_old_unfinished_set() {
    // Terminal children never hold the gate.
    for terminal in [
        SnapshotPhase::Succeeded,
        SnapshotPhase::Failed,
        SnapshotPhase::Deleting,
        SnapshotPhase::Discovered,
        SnapshotPhase::Unchanged,
    ] {
        let runs = classify_active_runs(&[run_in_phase("a", Some(terminal.clone()), false)]);
        assert_eq!(runs, ActiveRuns::default(), "{terminal:?}");
    }
    // In-flight (and status-less) children do.
    for unfinished in [
        None,
        Some(SnapshotPhase::Pending),
        Some(SnapshotPhase::Running),
    ] {
        let runs = classify_active_runs(&[run_in_phase("a", unfinished.clone(), false)]);
        assert!(runs.active, "{unfinished:?}");
        assert_eq!(runs.unreadable, None, "only an Unknown phase is unreadable");
    }
    // A terminating child is excluded outright, whatever its phase.
    assert_eq!(
        classify_active_runs(&[run_in_phase("a", Some(SnapshotPhase::Running), true)]),
        ActiveRuns::default()
    );
}

#[test]
fn an_unreadable_phase_holds_the_gate_and_is_named() {
    // Fails CLOSED (it may be a live run under a newer operator) — but this
    // build can never see it finish, so the blocker must be NAMED, not just
    // counted, or the schedule stops firing with nothing saying why (#359).
    let runs = classify_active_runs(&[run_in_phase(
        "nightly-20260807",
        Some(SnapshotPhase::Unknown("Quiescing".into())),
        true, // terminating: excluded, so this one must NOT register
    )]);
    assert_eq!(
        runs,
        ActiveRuns::default(),
        "a terminating child is skipped"
    );

    let runs = classify_active_runs(&[
        run_in_phase("finished", Some(SnapshotPhase::Succeeded), false),
        run_in_phase(
            "nightly-20260807",
            Some(SnapshotPhase::Unknown("Quiescing".into())),
            false,
        ),
    ]);
    assert!(runs.active);
    assert_eq!(
        runs.unreadable,
        Some(UnreadableRun {
            snapshot: "nightly-20260807".into(),
            phase: "Quiescing".into(),
        })
    );

    // Under the default `Forbid` this is what stops the schedule dead: the
    // gate says Wait, and no future reconcile of THIS build can change that.
    let spec = schedule_spec("0 3 * * *", false, ConcurrencyPolicy::Forbid, None);
    assert_eq!(
        slot_disposition(
            &spec,
            at(2026, 8, 4, 3, 0),
            at(2026, 8, 4, 3, 5),
            runs.active
        ),
        SlotDisposition::Wait
    );
    // `Allow` declares overlap, so an unreadable run does not block it — the
    // reconciler's `blocker` filter keys on the disposition for exactly this.
    let allow = schedule_spec("0 3 * * *", false, ConcurrencyPolicy::Allow, None);
    assert_eq!(
        slot_disposition(
            &allow,
            at(2026, 8, 4, 3, 0),
            at(2026, 8, 4, 3, 5),
            runs.active
        ),
        SlotDisposition::Fire
    );
}

#[test]
fn the_runnable_gate_is_set_and_cleared_from_the_same_fact() {
    use crate::consts::{BLOCKED_ON_UNREADABLE_RUN_REASON, SCHEDULE_RUNNABLE_CONDITION};
    let mut sched = SnapshotSchedule::new(
        "nightly",
        kopiur_api::SnapshotScheduleSpec {
            policy_ref: None,
            policy_selector: None,
            schedule: schedule_spec("0 3 * * *", false, ConcurrencyPolicy::Forbid, None),
            failed_jobs_history_limit: None,
            deletion: None,
            readiness: None,
        },
    );
    sched.metadata.namespace = Some("apps".into());
    sched.metadata.generation = Some(2);

    let blocked = UnreadableRun {
        snapshot: "nightly-20260807".into(),
        phase: "Quiescing".into(),
    };
    let (conditions, _) = schedule_ready_status(
        &sched,
        None,
        Some(ScheduleHold::Unreadable(&blocked)),
        None,
        &no_runs(),
        Default::default(),
    );
    let conds: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> =
        serde_json::from_value(conditions).unwrap();
    let gate = conds
        .iter()
        .find(|c| c.type_ == SCHEDULE_RUNNABLE_CONDITION)
        .expect("the runnable gate is written");
    assert_eq!(gate.status, "False");
    assert_eq!(gate.reason, BLOCKED_ON_UNREADABLE_RUN_REASON);
    // The message must name BOTH the blocking Snapshot and the raw phase —
    // without them the operator cannot act on it.
    assert!(
        gate.message.contains("nightly-20260807"),
        "{}",
        gate.message
    );
    assert!(gate.message.contains("Quiescing"), "{}", gate.message);

    // The registry row and the writer agree — the whole point of #359's
    // shared-by-construction fix. (M3's doctor reads the same row.)
    let row = kopiur_api::gates::STRUCTURAL_GATES
        .iter()
        .find(|g| g.matches(&gate.type_, &gate.status, &gate.reason))
        .expect("the gate this reconciler writes must be registered");
    assert!(row.applies_to.covers_snapshot_schedule());

    // Clearing: the SAME function with no blocker flips it back, so a
    // resolved outage does not read as permanent.
    sched.status = Some(kopiur_api::SnapshotScheduleStatus {
        conditions: conds,
        ..Default::default()
    });
    assert!(recorded_blocked_on_unreadable(&sched));
    let (cleared, _) =
        schedule_ready_status(&sched, None, None, None, &no_runs(), Default::default());
    let cleared: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> =
        serde_json::from_value(cleared).unwrap();
    let gate = cleared
        .iter()
        .find(|c| c.type_ == SCHEDULE_RUNNABLE_CONDITION)
        .expect("still present, just True");
    assert_eq!(gate.status, "True");
    sched.status = Some(kopiur_api::SnapshotScheduleStatus {
        conditions: cleared,
        ..Default::default()
    });
    assert!(!recorded_blocked_on_unreadable(&sched));
}
