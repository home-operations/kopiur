//! #871 D7: a full run does everything a quick run does (full ⊇ quick), so a
//! FULL success folded after a QUICK failure heals the quick track too —
//! `LastRunSucceeded` no longer stays False on a quick failure the full run
//! already made good.

use super::*;
use kopiur_api::common::RunVerdict;

fn run(verdict: RunVerdict, streak: i64) -> RunStatus {
    RunStatus {
        last_outcome: Some(verdict),
        consecutive_failures: Some(streak),
        ..Default::default()
    }
}

fn st(quick: Option<RunStatus>, full: Option<RunStatus>) -> MaintenanceStatus {
    MaintenanceStatus {
        quick,
        full,
        ..Default::default()
    }
}

#[test]
fn a_full_success_heals_an_earlier_quick_failure() {
    let s = st(
        Some(run(RunVerdict::Failed, 2)),
        Some(run(RunVerdict::Succeeded, 0)),
    );
    let healed = healed_quick(Some(&s), MaintenanceMode::Full, &RunVerdict::Succeeded)
        .expect("quick is healed");
    assert_eq!(healed.last_outcome, Some(RunVerdict::Succeeded));
    assert_eq!(healed.consecutive_failures, Some(0));
    let mut after = s.clone();
    after.quick = Some(healed);
    assert_eq!(
        maintenance_run_health(Some(&after)).verdict,
        Some(RunVerdict::Succeeded)
    );
}

#[test]
fn only_a_full_success_heals_and_only_a_quick_failure() {
    let failing_quick = st(Some(run(RunVerdict::Failed, 1)), None);
    assert!(
        healed_quick(
            Some(&failing_quick),
            MaintenanceMode::Full,
            &RunVerdict::Failed
        )
        .is_none()
    );
    assert!(
        healed_quick(
            Some(&failing_quick),
            MaintenanceMode::Quick,
            &RunVerdict::Succeeded
        )
        .is_none()
    );
    let healthy_quick = st(Some(run(RunVerdict::Succeeded, 0)), None);
    assert!(
        healed_quick(
            Some(&healthy_quick),
            MaintenanceMode::Full,
            &RunVerdict::Succeeded
        )
        .is_none()
    );
    assert!(healed_quick(None, MaintenanceMode::Full, &RunVerdict::Succeeded).is_none());
    // A quick failure folded AFTER the full success stands.
    let later = st(
        Some(run(RunVerdict::Failed, 1)),
        Some(run(RunVerdict::Succeeded, 0)),
    );
    assert_eq!(
        maintenance_run_health(Some(&later)).verdict,
        Some(RunVerdict::Failed)
    );
}
