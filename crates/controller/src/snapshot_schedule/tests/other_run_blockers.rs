use super::*;

fn pg_target() -> Vec<PolicyRef> {
    vec![PolicyRef {
        name: "pg".into(),
        namespace: None,
    }]
}

#[test]
fn a_manual_run_of_the_target_policy_blocks_the_slot() {
    let rows = [manual_run(
        "pg-manual-1",
        "pg",
        Some(SnapshotPhase::Running),
    )];
    let blockers = slot_blockers(&rows, &[], "apps", &pg_target());
    assert_eq!(blockers, vec![ActiveRun::Foreign("pg-manual-1".into())]);
    assert_eq!(first_foreign_run(&blockers).as_deref(), Some("pg-manual-1"));
}

/// A foreign run that is not moving data must never hold the slot: a manual
/// Snapshot stuck `Pending` forever (no privileged opt-in, missing repository)
/// would otherwise silence the schedule indefinitely. Failing open here only
/// risks the pre-#584 overlap, never data loss.
#[test]
fn a_foreign_run_that_is_not_running_does_not_block() {
    for phase in [None, Some(SnapshotPhase::Pending)] {
        let rows = [manual_run("stuck", "pg", phase.clone())];
        assert!(
            slot_blockers(&rows, &[], "apps", &pg_target()).is_empty(),
            "a {phase:?} foreign run must not hold the slot"
        );
    }
}

/// An unreadable phase on a FOREIGN run is someone else's run (likely a newer
/// operator's): it must not wedge this schedule.
#[test]
fn an_unknown_phase_foreign_run_does_not_block() {
    let rows = [manual_run(
        "newer",
        "pg",
        Some(SnapshotPhase::Unknown("Copying".into())),
    )];
    assert!(slot_blockers(&rows, &[], "apps", &pg_target()).is_empty());
}

/// Own runs keep the concurrency gate's unfinished set, `Unknown` included
/// (fail closed — that gate is `BlockedOnUnreadable`).
#[test]
fn own_runs_keep_the_unfinished_set() {
    for phase in [
        None,
        Some(SnapshotPhase::Pending),
        Some(SnapshotPhase::Running),
        Some(SnapshotPhase::Unknown("Copying".into())),
    ] {
        let own = manual_run("nightly-1", "pg", phase.clone());
        assert_eq!(
            slot_blockers(
                std::slice::from_ref(&own),
                std::slice::from_ref(&own),
                "apps",
                &pg_target()
            ),
            vec![ActiveRun::Own("nightly-1".into())],
            "{phase:?}"
        );
    }
}

#[test]
fn a_run_of_a_different_policy_does_not_block() {
    let rows = [manual_run("other", "redis", Some(SnapshotPhase::Running))];
    assert!(slot_blockers(&rows, &[], "apps", &pg_target()).is_empty());
    // A row with no policyRef (a discovered catalog row) never matches.
    let mut discovered = manual_run("disc", "pg", Some(SnapshotPhase::Running));
    discovered.spec.policy_ref = None;
    assert!(slot_blockers(&[discovered], &[], "apps", &pg_target()).is_empty());
}

#[test]
fn the_policy_match_is_the_typed_ref_not_the_labels() {
    // Labels claim `pg`, the typed ref says `redis`: not a blocker.
    let mut lying = manual_run("lying", "redis", Some(SnapshotPhase::Running));
    lying
        .metadata
        .labels
        .as_mut()
        .unwrap()
        .insert(kopiur_api::consts::CONFIG_LABEL.to_string(), "pg".into());
    assert!(slot_blockers(&[lying], &[], "apps", &pg_target()).is_empty());
}

#[test]
fn finished_or_terminating_runs_do_not_block() {
    for phase in [
        SnapshotPhase::Succeeded,
        SnapshotPhase::Failed,
        SnapshotPhase::Deleting,
        SnapshotPhase::Discovered,
        SnapshotPhase::Unchanged,
    ] {
        let rows = [manual_run("done", "pg", Some(phase.clone()))];
        assert!(
            slot_blockers(&rows, &[], "apps", &pg_target()).is_empty(),
            "{phase:?} must not block"
        );
    }
    let mut leaving = manual_run("leaving", "pg", Some(SnapshotPhase::Running));
    leaving.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    assert!(slot_blockers(&[leaving], &[], "apps", &pg_target()).is_empty());
}

#[test]
fn slot_blockers_scope_to_the_namespace_and_resolve_ref_namespaces() {
    // Same policy name in another namespace: not ours.
    let mut elsewhere = manual_run("x", "pg", Some(SnapshotPhase::Running));
    elsewhere.metadata.namespace = Some("other".into());
    assert!(slot_blockers(&[elsewhere], &[], "apps", &pg_target()).is_empty());
    // An explicit ref namespace equal to the default resolves the same.
    let mut explicit = manual_run("y", "pg", Some(SnapshotPhase::Running));
    explicit.spec.policy_ref.as_mut().unwrap().namespace = Some("apps".into());
    assert_eq!(
        slot_blockers(&[explicit], &[], "apps", &pg_target()),
        vec![ActiveRun::Foreign("y".into())]
    );
    // A ref to `pg` in ANOTHER namespace is a different policy.
    let mut cross = manual_run("z", "pg", Some(SnapshotPhase::Running));
    cross.spec.policy_ref.as_mut().unwrap().namespace = Some("db".into());
    assert!(slot_blockers(&[cross], &[], "apps", &pg_target()).is_empty());
}

#[test]
fn own_runs_are_classified_own_and_never_reported_as_foreign() {
    let mut own = manual_run("nightly-20260804030000", "pg", Some(SnapshotPhase::Running));
    own.metadata.labels = Some(BTreeMap::from([(
        crate::consts::SCHEDULE_LABEL.to_string(),
        "nightly".to_string(),
    )]));
    let manual = manual_run("pg-manual-1", "pg", Some(SnapshotPhase::Running));
    let blockers = slot_blockers(
        &[own.clone(), manual.clone()],
        std::slice::from_ref(&own),
        "apps",
        &pg_target(),
    );
    assert_eq!(
        blockers,
        vec![
            ActiveRun::Own("nightly-20260804030000".into()),
            ActiveRun::Foreign("pg-manual-1".into()),
        ]
    );
    assert_eq!(first_foreign_run(&blockers).as_deref(), Some("pg-manual-1"));
    // Own runs alone: no foreign hold (the own gate handles them).
    let only_own = slot_blockers(
        std::slice::from_ref(&own),
        std::slice::from_ref(&own),
        "apps",
        &pg_target(),
    );
    assert_eq!(first_foreign_run(&only_own), None);
}

#[test]
fn only_a_firing_forbid_or_replace_slot_checks_for_other_runs() {
    use ConcurrencyPolicy::{Allow, Forbid, Replace};
    use SlotDisposition::{Fire, SkipExpired, Wait};
    for policy in [Forbid, Replace] {
        assert!(needs_other_run_check(policy, Fire), "{policy:?}");
        assert!(!needs_other_run_check(policy, Wait), "{policy:?}");
        assert!(!needs_other_run_check(policy, SkipExpired), "{policy:?}");
    }
    for d in [Fire, Wait, SkipExpired] {
        assert!(!needs_other_run_check(Allow, d), "Allow is unchanged");
    }
}

#[test]
fn the_other_run_hold_is_set_and_cleared_from_the_same_fact() {
    let schedule = schedule_fixture("apps", "nightly", ConcurrencyPolicy::Forbid);
    let find = |conds: &serde_json::Value| {
        conds
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["type"] == "HeldByOtherRun")
            .cloned()
            .unwrap()
    };
    let (held, _) = schedule_ready_status(
        &schedule,
        None,
        Some(ScheduleHold::OtherRun("pg-manual-1")),
        None,
        &no_runs(),
        Default::default(),
    );
    let c = find(&held);
    assert_eq!(c["status"], "True");
    assert_eq!(c["reason"], "OtherRunActive");
    let msg = c["message"].as_str().unwrap();
    assert_eq!(
        msg,
        "Waiting for Snapshot apps/pg-manual-1 (a manual or other run of this policy) \
             to finish."
    );
    let (clear, _) =
        schedule_ready_status(&schedule, None, None, None, &no_runs(), Default::default());
    assert_eq!(find(&clear)["status"], "False");
}
