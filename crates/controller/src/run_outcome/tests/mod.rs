use super::*;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kopiur_api::consts::{
    LAST_RUN_FAILED_READY_REASON, LAST_RUN_SUCCEEDED_CONDITION, NO_COMPLETED_RUN_REASON,
    RUN_FAILED_REASON, RUN_SUCCEEDED_REASON, TRIGGERED_RUN_FAILED_REASON,
    TRIGGERED_RUN_IN_PROGRESS_REASON,
};

fn health(verdict: Option<RunVerdict>, streak: u32) -> RunHealth {
    RunHealth {
        verdict,
        streak,
        detail: "snapshot app/data-1 failed".into(),
    }
}

fn all_verdicts() -> Vec<Option<RunVerdict>> {
    vec![
        None,
        Some(RunVerdict::Succeeded),
        Some(RunVerdict::Failed),
        Some(RunVerdict::Unknown("Partial".into())),
    ]
}

fn all_gates() -> Vec<TriggerGate> {
    vec![
        TriggerGate::Clear,
        TriggerGate::InProgress("token t1 running".into()),
        TriggerGate::Failed("token t1 failed".into()),
        TriggerGate::HeldNoSources,
    ]
}

#[test]
fn reconciled_mode_never_overrides() {
    for verdict in all_verdicts() {
        for streak in [0, 1, 5] {
            for gate in all_gates() {
                let h = health(verdict.clone(), streak);
                assert_eq!(
                    fold_readiness(ReadinessMode::Reconciled, 1, &h, &gate),
                    None,
                    "verdict={verdict:?} streak={streak} gate={gate:?}"
                );
            }
        }
    }
}

#[test]
fn failed_below_threshold_is_ready() {
    let h = health(Some(RunVerdict::Failed), 1);
    assert_eq!(
        fold_readiness(ReadinessMode::RunOutcome, 2, &h, &TriggerGate::Clear),
        None
    );
}

#[test]
fn failed_at_threshold_stalls() {
    let h = health(Some(RunVerdict::Failed), 2);
    let o = fold_readiness(ReadinessMode::RunOutcome, 2, &h, &TriggerGate::Clear)
        .expect("a failure streak at the threshold overrides Ready");
    assert_eq!(o.outcome, io::ReadyOutcome::Stalled);
    assert_eq!(o.reason, LAST_RUN_FAILED_READY_REASON);
    assert!(
        o.message.contains("snapshot app/data-1 failed"),
        "{}",
        o.message
    );
    assert!(o.message.contains("Fix:"), "{}", o.message);
}

#[test]
fn succeeded_and_unknown_verdicts_never_gate() {
    for verdict in [RunVerdict::Succeeded, RunVerdict::Unknown("Partial".into())] {
        let h = health(Some(verdict), 9);
        assert_eq!(
            fold_readiness(ReadinessMode::RunOutcome, 1, &h, &TriggerGate::Clear),
            None
        );
    }
}

#[test]
fn trigger_in_progress_beats_failed_verdict() {
    let h = health(Some(RunVerdict::Failed), 5);
    for gate in [
        TriggerGate::InProgress("token t1 running".into()),
        TriggerGate::HeldNoSources,
    ] {
        let o = fold_readiness(ReadinessMode::RunOutcome, 1, &h, &gate).expect("override");
        assert_eq!(o.outcome, io::ReadyOutcome::Reconciling, "{gate:?}");
        assert_eq!(o.reason, TRIGGERED_RUN_IN_PROGRESS_REASON);
    }
}

#[test]
fn trigger_failed_message_says_change_token() {
    let h = health(Some(RunVerdict::Succeeded), 0);
    let gate = TriggerGate::Failed("token t1 failed".into());
    let o = fold_readiness(ReadinessMode::RunOutcome, 1, &h, &gate).expect("override");
    assert_eq!(o.outcome, io::ReadyOutcome::Stalled);
    assert_eq!(o.reason, TRIGGERED_RUN_FAILED_REASON);
    assert!(o.message.contains("spec.trigger.manual"), "{}", o.message);
    assert!(
        o.message
            .ends_with("Fix: change spec.trigger.manual to retry."),
        "{}",
        o.message
    );
}

#[test]
fn no_completed_run_is_ready_and_condition_unknown() {
    let h = health(None, 0);
    assert_eq!(
        fold_readiness(ReadinessMode::RunOutcome, 1, &h, &TriggerGate::Clear),
        None
    );
    let conds = last_run_condition(&[], Some(3), &h);
    assert_eq!(conds.len(), 1);
    let c = &conds[0];
    assert_eq!(c.type_, LAST_RUN_SUCCEEDED_CONDITION);
    assert_eq!(c.status, "Unknown");
    assert_eq!(c.reason, NO_COMPLETED_RUN_REASON);
    assert_eq!(c.observed_generation, Some(3));
}

#[test]
fn unknown_verdict_condition_names_the_value() {
    let h = health(Some(RunVerdict::Unknown("Partial".into())), 0);
    let conds = last_run_condition(&[], Some(1), &h);
    assert_eq!(conds[0].status, "Unknown");
    assert!(conds[0].message.contains("Partial"), "{}", conds[0].message);
}

#[test]
fn last_run_condition_both_polarities() {
    let old = Time(k8s_openapi::jiff::Timestamp::from_second(1_000_000).unwrap());
    let failed = health(Some(RunVerdict::Failed), 1);
    let mut conds = last_run_condition(&[], Some(1), &failed);
    assert_eq!(conds[0].status, "False");
    assert_eq!(conds[0].reason, RUN_FAILED_REASON);
    assert!(conds[0].message.contains("snapshot app/data-1 failed"));
    conds[0].last_transition_time = old.clone();

    // Same polarity again: the transition time is preserved.
    let again = last_run_condition(&conds, Some(1), &failed);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].last_transition_time, old);

    // Flip to True: still one condition, transition time bumped.
    let ok = health(Some(RunVerdict::Succeeded), 0);
    let flipped = last_run_condition(&again, Some(2), &ok);
    assert_eq!(flipped.len(), 1);
    assert_eq!(flipped[0].status, "True");
    assert_eq!(flipped[0].reason, RUN_SUCCEEDED_REASON);
    assert_ne!(flipped[0].last_transition_time, old);
}

mod edges;
