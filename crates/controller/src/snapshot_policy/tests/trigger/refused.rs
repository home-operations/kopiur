//! #871 M5: a permanent source-expansion error (e.g. two matched PVCs that
//! resolve to the same kopia source path) must not fail the whole policy pass
//! forever while the token is non-terminal: the token is refused `Failed`
//! with a what/why/fix gate message, and the pass goes on.

use super::*;
use kopiur_api::consts::TRIGGER_SOURCES_INVALID_REASON;

#[test]
fn an_expansion_error_refuses_the_token_instead_of_failing_the_pass() {
    let p = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let plan = plan_for_expansion(&p, true, Err("two PVCs share /pvc/data".into()), &[], now());
    let TriggerPlan::Refused { status } = plan else {
        panic!("expected Refused, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Failed));
    assert_eq!(
        status.reason.as_deref(),
        Some(TRIGGER_SOURCES_INVALID_REASON)
    );
    assert_eq!(status.completed_at, Some(now().to_rfc3339()));
    assert!(status.snapshots.is_empty(), "nothing was created");
    // The gate explains what/why/fix.
    let TriggerGate::Failed(why) = trigger_gate(p.spec.trigger.as_ref(), Some(&status), &[]) else {
        panic!("a refused token gates as Failed");
    };
    assert!(why.contains("could not be expanded"), "{why}");
    assert!(why.contains("new token"), "{why}");
}

#[test]
fn a_terminal_token_or_no_token_ignores_the_expansion_error() {
    let failed = recorded(TOKEN, "Failed", &[]);
    let p = trig_policy(true, manual(TOKEN), failed);
    assert_eq!(
        plan_for_expansion(&p, true, Err("x".into()), &[], now()),
        TriggerPlan::Idle
    );
    let none = trig_policy(true, serde_json::Value::Null, serde_json::Value::Null);
    assert_eq!(
        plan_for_expansion(&none, true, Err("x".into()), &[], now()),
        TriggerPlan::Idle
    );
    // Ok cells behave exactly like trigger_plan.
    let p = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p, TOKEN, &["a"]);
    assert_eq!(
        plan_for_expansion(&p, true, Ok(cells.clone()), &[], now()),
        trigger_plan(&p, true, &cells, &[], now())
    );
}
