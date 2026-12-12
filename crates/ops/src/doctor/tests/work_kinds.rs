//! #871 D19: work-listing degradation is recorded PER KIND, and each check
//! carries only the kinds it reads — run-outcomes reads schedules, policies
//! and maintenances, never Snapshots/Restores — and a `?checks=run-outcomes`
//! run does not list Snapshots or Restores at all.

use super::*;

#[test]
fn run_outcomes_alone_lists_no_snapshots_or_restores() {
    let only = params_for(Some(BTreeSet::from([DoctorCheck::RunOutcomes])));
    assert_eq!(
        work_kinds_for(&only),
        vec![
            WorkKind::Schedules,
            WorkKind::Policies,
            WorkKind::Maintenances
        ]
    );
    let stuck = params_for(Some(BTreeSet::from([DoctorCheck::NoStuckWork])));
    let kinds = work_kinds_for(&stuck);
    assert!(kinds.contains(&WorkKind::Snapshots) && kinds.contains(&WorkKind::Restores));
    assert!(!kinds.contains(&WorkKind::Maintenances), "{kinds:?}");
    assert!(work_kinds_for(&params_for(Some(BTreeSet::new()))).is_empty());
    assert_eq!(work_kinds_for(&params_for(None)).len(), WorkKind::ALL.len());
}

#[test]
fn an_unlistable_snapshot_kind_does_not_degrade_run_outcomes() {
    let mut w = run_work_fixture();
    w.degraded
        .push((WorkKind::Snapshots, forbidden("snapshots")));
    let checks = work_checks(&w, &params_for(None), now());
    let by_id = |c: DoctorCheck| checks.iter().find(|r| r.check == c).expect("ran");
    assert_eq!(
        by_id(DoctorCheck::NoStuckWork).denied,
        vec![Denial::new("list", "snapshots", None)]
    );
    assert!(
        by_id(DoctorCheck::RunOutcomes).denied.is_empty(),
        "{checks:?}"
    );
    assert!(matches!(
        by_id(DoctorCheck::RunOutcomes).outcome,
        Outcome::Pass
    ));
}

fn run_work_fixture() -> Work {
    work(Vec::new(), Vec::new())
}
