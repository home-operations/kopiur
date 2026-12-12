//! #871 review follow-ups (D2/D4): the fold's edge cases and the shared name
//! capping.

use super::*;
use kopiur_api::consts::UNRECOGNIZED_VERDICT_REASON;

#[test]
fn threshold_zero_behaves_as_one() {
    let h = health(Some(RunVerdict::Failed), 1);
    let zero = fold_readiness(ReadinessMode::RunOutcome, 0, &h, &TriggerGate::Clear);
    let one = fold_readiness(ReadinessMode::RunOutcome, 1, &h, &TriggerGate::Clear);
    assert_eq!(zero, one);
    assert_eq!(zero.expect("stalls").reason, LAST_RUN_FAILED_READY_REASON);
    // And a success never stalls at 0.
    let ok = health(Some(RunVerdict::Succeeded), 0);
    assert_eq!(
        fold_readiness(ReadinessMode::RunOutcome, 0, &ok, &TriggerGate::Clear),
        None
    );
}

#[test]
fn failed_trigger_gate_beats_a_failed_verdict() {
    let h = health(Some(RunVerdict::Failed), 9);
    let o = fold_readiness(
        ReadinessMode::RunOutcome,
        1,
        &h,
        &TriggerGate::Failed("token t1 failed".into()),
    )
    .expect("stalls");
    assert_eq!(o.reason, TRIGGERED_RUN_FAILED_REASON);
}

#[test]
fn unknown_verdict_condition_reason_is_unrecognized_verdict() {
    let c = last_run_condition(
        &[],
        Some(1),
        &health(Some(RunVerdict::Unknown("Partial".into())), 0),
    );
    let c = c
        .iter()
        .find(|c| c.type_ == LAST_RUN_SUCCEEDED_CONDITION)
        .expect("written");
    assert_eq!(c.status, "Unknown");
    assert_eq!(c.reason, UNRECOGNIZED_VERDICT_REASON);
}

#[test]
fn empty_detail_falls_back_instead_of_rendering_colon_dot() {
    let h = RunHealth {
        verdict: Some(RunVerdict::Failed),
        streak: 1,
        detail: String::new(),
    };
    let o = fold_readiness(ReadinessMode::RunOutcome, 1, &h, &TriggerGate::Clear).expect("stalls");
    assert!(!o.message.contains(": ."), "{}", o.message);
    assert!(o.message.contains("see status"), "{}", o.message);
    let t = fold_readiness(
        ReadinessMode::RunOutcome,
        1,
        &h,
        &TriggerGate::Failed(String::new()),
    )
    .expect("stalls");
    assert!(!t.message.contains(": ."), "{}", t.message);
    let c = last_run_condition(&[], Some(1), &h);
    let c = c
        .iter()
        .find(|c| c.reason == RUN_FAILED_REASON)
        .expect("False");
    assert!(!c.message.contains(": ."), "{}", c.message);
}

#[test]
fn cap_names_lists_at_most_the_cap_then_counts_the_rest() {
    assert_eq!(cap_names(&["a", "b"], 2), "a, b");
    assert_eq!(cap_names(&["a", "b"], 5), "a, b, and 3 more");
    let many: Vec<String> = (0..12).map(|i| format!("s{i:02}")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    let out = cap_names(&refs, refs.len());
    assert!(out.starts_with("s00, s01"), "{out}");
    assert!(out.ends_with(", and 2 more"), "{out}");
    assert!(!out.contains("s10"), "{out}");
}
