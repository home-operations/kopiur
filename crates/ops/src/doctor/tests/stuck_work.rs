use super::*;

fn hour() -> chrono::Duration {
    chrono::Duration::hours(1)
}

/// #813: an old populator `Restore` caught by an outage is not "stuck for
/// months". Its wait is measured from when it began; a wait that itself
/// outlasts the threshold is still reported.
#[test]
fn a_restore_waiting_on_its_repository_is_aged_from_when_the_wait_began() {
    let waiting = |reason: &str, since_minutes: i64| {
        let mut ready = condition("Ready", "False", reason, "waiting");
        ready["lastTransitionTime"] = ago(since_minutes).into();
        // Created 90 days ago: a restore-on-create populator kept in Git.
        restore_at("Pending", 90 * 24 * 60, vec![ready])
    };
    for reason in ["RepositoryNotReady", "AwaitingRepositoryRetry"] {
        assert_eq!(
            restore_stuck(&waiting(reason, 5), None, now(), hour()),
            None,
            "{reason}: five minutes into an outage is not stuck"
        );
        assert_eq!(
            restore_stuck(&waiting(reason, 120), None, now(), hour()),
            Some(StuckKind::Overdue),
            "{reason}: two hours of waiting is worth reporting"
        );
    }
    // Any other Pending restore is aged from creation, as before.
    assert_eq!(
        restore_stuck(&waiting("WaitingForSnapshot", 5), None, now(), hour()),
        Some(StuckKind::Overdue)
    );
}

/// 90 days: how old a populator `Restore` kept in Git usually is.
const OLD: i64 = 90 * 24 * 60;

fn awaiting_claim(status: &str, since_minutes: i64) -> serde_json::Value {
    let mut c = condition(
        kopiur_api::consts::AWAITING_CLAIM_CONDITION,
        status,
        "ClaimState",
        "claims",
    );
    c["lastTransitionTime"] = ago(since_minutes).into();
    c
}

/// #915: an unclaimed populator is parked on purpose, for as long as it takes.
/// Only a real block, or a phase this plugin cannot read, is worth reporting.
#[test]
fn an_unclaimed_populator_restore_is_never_overdue() {
    let unclaimed = |phase: &str, extra: Vec<serde_json::Value>| {
        let mut conditions = vec![awaiting_claim("True", OLD)];
        conditions.extend(extra);
        restore_stuck(&restore_at(phase, OLD, conditions), None, now(), hour())
    };
    assert_eq!(unclaimed("Pending", vec![]), None);
    assert!(matches!(
        unclaimed("Pending", vec![mover_blocked_condition()]),
        Some(StuckKind::Blocked { .. })
    ));
    assert!(matches!(
        unclaimed("Quiescing", vec![]),
        Some(StuckKind::UnknownPhase { .. })
    ));
}

/// #915: a claimed populator's clock starts at the claim, not at creation.
#[test]
fn a_claimed_populator_restore_is_aged_from_the_claim() {
    let claimed = |since| restore_at("Restoring", OLD, vec![awaiting_claim("False", since)]);
    assert_eq!(restore_stuck(&claimed(5), None, now(), hour()), None);
    assert_eq!(
        restore_stuck(&claimed(120), None, now(), hour()),
        Some(StuckKind::Overdue)
    );
}

/// #915: a suspended repository is a deliberate pause; what it holds is not
/// stuck. When a recorded suspension is believed is `held_work`'s subject.
#[test]
fn work_held_by_a_suspended_repository_is_not_overdue() {
    let held = || {
        vec![condition(
            "Ready",
            "False",
            kopiur_api::consts::REPOSITORY_SUSPENDED_REASON,
            "held",
        )]
    };
    let suspended = RepositoryNow {
        suspended: true,
        not_ready_since: None,
    };
    let snapshot = snap_at("Pending", OLD, held());
    assert_eq!(
        snapshot_stuck(&snapshot, Some(&suspended), now(), hour()),
        None
    );
    let restore = restore_at("Pending", OLD, held());
    assert_eq!(
        restore_stuck(&restore, Some(&suspended), now(), hour()),
        None
    );
}

fn schedule_with(conditions: Vec<serde_json::Value>) -> SnapshotSchedule {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotSchedule",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": { "policyRef": { "name": "nightly" }, "schedule": { "cron": "0 2 * * *" } },
        "status": { "conditions": conditions },
    }))
    .expect("schedule fixture")
}

// --- the #359 regressions -----------------------------------------------

#[test]
fn blocked_snapshot_fails_immediately_under_threshold() {
    // THE issue: a Snapshot parked on `MoverPermitted=False` one minute ago.
    // The pre-fix check looked only at phase + a 1h age, so this reported
    // all-green for an hour — of an outage that never self-heals.
    let w = work(
        vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
        vec![],
    );
    let outcome = check_stuck(&w, std::time::Duration::from_secs(3600), now());
    let (what, why, fix) = fail_parts(&outcome);
    assert!(what.contains("snapshot media/nightly-1"), "{what}");
    assert!(what.contains("MoverPermitted=False"), "{what}");
    assert!(
        what.contains("PrivilegedMoverNotPermitted"),
        "the registry reason must be named: {what}"
    );
    assert!(
        what.contains("kubectl annotate namespace media"),
        "the operator's fix command must be quoted verbatim: {what}"
    );
    assert!(why.contains("never self-heals"), "{why}");
    assert!(fix.contains("operator's own diagnosis"), "{fix}");
}

#[test]
fn a_blocked_object_is_dated_by_when_its_gate_tripped() {
    let w = work(
        vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
        vec![],
    );
    let (_, objects) = stuck(&w, std::time::Duration::from_secs(3600), now());
    assert_eq!(objects.len(), 1);
    let tripped: DateTime<Utc> = ago(5).parse().unwrap();
    assert_eq!(objects[0].at, Some(tripped));
}

#[test]
fn blocked_restore_mirrors_the_snapshot_gate() {
    let w = work(
        vec![],
        vec![restore_at("Pending", 1, vec![mover_blocked_condition()])],
    );
    let (what, ..) = fail_parts(&check_stuck(
        &w,
        std::time::Duration::from_secs(3600),
        now(),
    ));
    assert!(what.contains("restore media/r1"), "{what}");
    assert!(what.contains("MoverPermitted=False"), "{what}");
}

#[test]
fn deleting_past_threshold_measured_from_deletion_timestamp() {
    // A wedged finalizer: deleted 3h ago, still Deleting, no gate condition.
    // The clock runs from the DELETION request.
    let s = snapshot(
        serde_json::json!({
            "name": "nightly-1",
            "namespace": "media",
            "creationTimestamp": ago(60 * 24 * 90),
            "deletionTimestamp": ago(180),
        }),
        serde_json::json!({ "phase": "Deleting" }),
    );
    let (what, ..) = fail_parts(&check_stuck(
        &work(vec![s], vec![]),
        std::time::Duration::from_secs(3600),
        now(),
    ));
    assert!(what.contains("non-terminal for longer than"), "{what}");
}

#[test]
fn routine_prune_of_old_snapshot_is_not_stuck() {
    // The false-positive the deletionTimestamp anchor exists to prevent: a
    // 90-day-old Snapshot deleted 60 seconds ago by a retention prune. Its
    // CREATION age is enormous; its deletion is seconds old.
    let s = snapshot(
        serde_json::json!({
            "name": "nightly-1",
            "namespace": "media",
            "creationTimestamp": ago(60 * 24 * 90),
            "deletionTimestamp": ago(1),
        }),
        serde_json::json!({ "phase": "Deleting" }),
    );
    assert!(matches!(
        check_stuck(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(3600),
            now()
        ),
        Outcome::Pass
    ));
}

#[test]
fn deletion_held_snapshot_is_blocked_not_overdue() {
    // The mass-deletion breaker holds the finalizer: age-independent, and
    // reported as the GATE (which names the ack command), not as "old".
    let s = snapshot(
        serde_json::json!({
            "name": "nightly-1",
            "namespace": "media",
            "creationTimestamp": ago(60 * 24 * 90),
            "deletionTimestamp": ago(1),
        }),
        serde_json::json!({
            "phase": "Deleting",
            "conditions": [condition(
                kopiur_api::consts::DELETION_HELD_CONDITION,
                "True",
                kopiur_api::consts::MASS_DELETION_BREAKER_REASON,
                "held pending acknowledgement; run: kubectl annotate repository nas …",
            )],
        }),
    );
    let (what, ..) = fail_parts(&check_stuck(
        &work(vec![s], vec![]),
        std::time::Duration::from_secs(3600),
        now(),
    ));
    assert!(what.contains("DeletionHeld=True"), "{what}");
    assert!(
        !what.contains("non-terminal for longer than"),
        "a held deletion is blocked, not overdue: {what}"
    );
}

#[test]
fn terminal_phases_are_never_stuck() {
    // Every terminal phase, even ancient, even carrying a stale gate
    // condition: finished work is `RecentFailures`' business.
    for phase in SnapshotPhase::ALL.iter().filter(|p| p.is_terminal()) {
        let s = snap_at(phase.label(), 60 * 24 * 30, vec![mover_blocked_condition()]);
        assert_eq!(
            snapshot_stuck(&s, None, now(), hour()),
            None,
            "terminal SnapshotPhase::{phase:?} must never be stuck"
        );
    }
    for phase in RestorePhase::ALL.iter().filter(|p| p.is_terminal()) {
        let r = restore_at(phase.label(), 60 * 24 * 30, vec![mover_blocked_condition()]);
        assert_eq!(
            restore_stuck(&r, None, now(), hour()),
            None,
            "terminal RestorePhase::{phase:?} must never be stuck"
        );
    }
    // …and every non-terminal one IS reported once it is old enough, so
    // this test cannot pass by classifying everything as finished.
    for phase in SnapshotPhase::ALL.iter().filter(|p| !p.is_terminal()) {
        let s = snap_at(phase.label(), 180, vec![]);
        assert_eq!(
            snapshot_stuck(&s, None, now(), hour()),
            Some(StuckKind::Overdue),
            "in-flight SnapshotPhase::{phase:?} past the threshold must be Overdue"
        );
    }
}

#[test]
fn unknown_phase_fails_with_upgrade_hint() {
    // A phase written by a NEWER operator. It decodes (M2's `Unknown`
    // fallback) instead of poisoning the list, and doctor says so.
    let s = snap_at("Quiescing", 1, vec![]);
    let (what, _, fix) = fail_parts(&check_stuck(
        &work(vec![s], vec![]),
        std::time::Duration::from_secs(3600),
        now(),
    ));
    assert!(what.contains("`Quiescing`"), "{what}");
    assert!(fix.contains("upgrade the plugin"), "{fix}");
}

#[test]
fn fresh_pending_work_is_not_stuck() {
    let w = work(
        vec![snap_at("Pending", 1, vec![])],
        vec![restore_at("Restoring", 1, vec![])],
    );
    assert!(matches!(
        check_stuck(&w, std::time::Duration::from_secs(3600), now()),
        Outcome::Pass
    ));
}

#[test]
fn pending_past_threshold_is_overdue() {
    let w = work(vec![snap_at("Pending", 180, vec![])], vec![]);
    let (what, why, fix) = fail_parts(&check_stuck(
        &w,
        std::time::Duration::from_secs(3600),
        now(),
    ));
    assert!(
        what.contains("non-terminal for longer than 3600s"),
        "{what}"
    );
    assert!(why.contains("unschedulable mover pod"), "{why}");
    assert!(fix.contains("--stuck-threshold"), "{fix}");
}

#[test]
fn unrelated_false_conditions_do_not_block() {
    // Only registry conditions gate. A `Ready=False` mid-reconcile, or a
    // health condition, must not make a healthy young object "blocked".
    let s = snap_at(
        "Running",
        1,
        vec![
            condition("Ready", "False", "Running", "the mover Job is running"),
            condition(
                kopiur_api::consts::INDEX_BLOB_HEALTH_CONDITION,
                "False",
                "TooManyIndexBlobs",
                "index blob count is high",
            ),
            // A gate row that belongs to a DIFFERENT kind: the scope filter
            // must reject it on a Snapshot.
            condition(
                kopiur_api::consts::SCHEDULE_RUNNABLE_CONDITION,
                "False",
                kopiur_api::consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
                "not a Snapshot-scoped gate",
            ),
        ],
    );
    assert_eq!(snapshot_stuck(&s, None, now(), hour()), None);
}

#[test]
fn readonly_repository_gate_warns_and_does_not_fail_the_run() {
    // A `Warn` registry row must not turn doctor red: a ReadOnly repository
    // is a legitimate deliberate configuration.
    let s = snap_at(
        "Pending",
        1,
        vec![condition(
            kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
            "False",
            kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
            "repository nas is ReadOnly; backups are refused",
        )],
    );
    let outcome = check_stuck(
        &work(vec![s], vec![]),
        std::time::Duration::from_secs(3600),
        now(),
    );
    let Outcome::Warn(msg) = &outcome else {
        panic!("a Warn-severity gate must warn, not fail: {outcome:?}");
    };
    assert!(msg.contains("RepositoryWritable=False"), "{msg}");
    assert_eq!(report(vec![outcome]).exit_code(), 0);
}

#[test]
fn an_unregistered_fail_row_reason_fails_naming_the_raw_reason_and_upgrade_fix() {
    // X-15: a gated condition tripped with a reason no row covers — a gate a
    // newer operator grew — takes the tripping row's severity. MoverPermitted
    // is a Fail row: the backups are not running, so doctor fails closed
    // (exactly as the console reports it), naming the raw reason and the
    // upgrade remedy.
    let s = snap_at(
        "Pending",
        1,
        vec![condition(
            kopiur_api::consts::MOVER_PERMITTED_CONDITION,
            "False",
            "SomeFutureRefusal",
            "refused for a reason from the future",
        )],
    );
    let outcome = check_stuck(
        &work(vec![s], vec![]),
        std::time::Duration::from_secs(3600),
        now(),
    );
    let (what, _why, fix) = fail_parts(&outcome);
    assert!(what.contains("SomeFutureRefusal"), "{what}");
    assert!(what.contains("newer than the plugin"), "{what}");
    assert!(fix.contains(UPGRADE_PLUGIN_FIX), "{fix}");
    assert_eq!(report(vec![outcome]).exit_code(), 1);
}

#[test]
fn an_unregistered_gate_never_downgrades_an_overdue_object() {
    // Ordering guard: an overdue object is reported as Overdue even when an
    // unregistered reason trips a Fail row (MoverPermitted) — the age verdict
    // is checked before the version-skew signal, which never masks it.
    let s = snap_at(
        "Pending",
        180,
        vec![condition(
            kopiur_api::consts::MOVER_PERMITTED_CONDITION,
            "False",
            "SomeFutureRefusal",
            "refused for a reason from the future",
        )],
    );
    assert_eq!(
        snapshot_stuck(&s, None, now(), hour()),
        Some(StuckKind::Overdue)
    );
}

#[test]
fn a_blocked_schedule_fails_and_names_the_blocking_snapshot() {
    // #359 one kind removed: under `concurrencyPolicy: Forbid` no further
    // backups run, while every object involved looks healthy.
    let w = Work {
        schedules: vec![schedule_with(vec![condition(
            kopiur_api::consts::SCHEDULE_RUNNABLE_CONDITION,
            "False",
            kopiur_api::consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
            "Snapshot `nightly-7` holds this schedule's concurrency gate at phase `Quiescing`",
        )])],
        ..Work::default()
    };
    let (what, ..) = fail_parts(&check_stuck(
        &w,
        std::time::Duration::from_secs(3600),
        now(),
    ));
    assert!(what.contains("snapshotschedule media/nightly"), "{what}");
    assert!(what.contains("ScheduleRunnable=False"), "{what}");
    assert!(what.contains("nightly-7"), "{what}");
}

#[test]
fn a_healthy_schedule_is_not_reported() {
    assert_eq!(
        schedule_stuck(&schedule_with(vec![condition(
            kopiur_api::consts::SCHEDULE_RUNNABLE_CONDITION,
            "True",
            "Runnable",
            "the schedule's concurrency gate is clear",
        )])),
        None
    );
}

#[test]
fn a_fail_severity_gate_outranks_a_warn_one_whatever_the_condition_order() {
    // `status.conditions` is an arbitrarily-ordered array: position must
    // not decide the verdict.
    let readonly = condition(
        kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
        "False",
        kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
        "repository nas is ReadOnly",
    );
    for conditions in [
        vec![readonly.clone(), mover_blocked_condition()],
        vec![mover_blocked_condition(), readonly],
    ] {
        let s = snap_at("Pending", 1, conditions);
        let kind = snapshot_stuck(&s, None, now(), hour()).expect("blocked");
        assert_eq!(kind.severity(), GateSeverity::Fail, "{kind:?}");
        assert!(
            kind.detail("1h").contains("MoverPermitted=False"),
            "{kind:?}"
        );
    }
}
