//! The token plan before any run finishes: minting, re-arming, holds, and
//! the concurrency/no-sources waits.

use super::*;

#[test]
fn no_token_is_idle() {
    let none = trig_policy(false, serde_json::Value::Null, serde_json::Value::Null);
    let cells = cells_for(&none, TOKEN, &[]);
    assert_eq!(
        trigger_plan(&none, true, &cells, &[], now()),
        TriggerPlan::Idle
    );
    let empty = trig_policy(false, serde_json::json!({}), serde_json::Value::Null);
    assert_eq!(
        trigger_plan(&empty, true, &cells, &[], now()),
        TriggerPlan::Idle
    );
}

#[test]
fn new_token_mints_every_cell() {
    let p = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p, TOKEN, &["a", "b"]);
    let TriggerPlan::Mint {
        cells: minted,
        status,
    } = trigger_plan(&p, true, &cells, &[], now())
    else {
        panic!("expected Mint");
    };
    assert_eq!(minted, cells);
    assert_eq!(status.manual.as_deref(), Some(TOKEN));
    assert_eq!(status.phase, Some(TriggerPhase::Running));
    assert_eq!(status.reason, None);
    let mut names: Vec<String> = cells.iter().map(|c| c.name.clone()).collect();
    names.sort();
    assert_eq!(status.snapshots, names);
    assert_eq!(status.requested_at, Some(now().to_rfc3339()));
    assert_eq!(status.completed_at, None);
}

#[test]
fn same_token_after_failed_does_not_remint() {
    let p = trig_policy(false, manual(TOKEN), recorded(TOKEN, "Failed", &["x"]));
    let cells = cells_for(&p, TOKEN, &[]);
    assert_eq!(
        trigger_plan(&p, true, &cells, &[], now()),
        TriggerPlan::Idle
    );
}

#[test]
fn changed_token_rearms() {
    let p = trig_policy(false, manual("v2"), recorded("v1", "Succeeded", &["old"]));
    let cells = cells_for(&p, "v2", &[]);
    let TriggerPlan::Mint {
        cells: minted,
        status,
    } = trigger_plan(&p, true, &cells, &[], now())
    else {
        panic!("expected Mint");
    };
    assert_eq!(minted.len(), 1);
    assert_eq!(status.manual.as_deref(), Some("v2"));
    assert_eq!(status.snapshots, vec![minted[0].name.clone()]);
    assert_eq!(status.requested_at, Some(now().to_rfc3339()));
}

#[test]
fn suspended_policy_waits_then_mints() {
    let p = trig_policy(false, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p, TOKEN, &[]);
    let waiting = trigger_plan(&p, false, &cells, &[], now());
    let TriggerPlan::Wait { status } = &waiting else {
        panic!("expected Wait, got {waiting:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Pending));
    assert_eq!(
        status.reason.as_deref(),
        Some(TRIGGER_WAITING_FOR_POLICY_REASON)
    );
    assert!(
        status.snapshots.is_empty(),
        "nothing is frozen while parked"
    );
    assert_eq!(parked_trigger_status(&p, now()).as_ref(), Some(status));

    // Unsuspended a pass later: the recorded Pending token mints, keeping its
    // original requestedAt.
    let later = now() + chrono::Duration::hours(1);
    let p = trig_policy(false, manual(TOKEN), serde_json::to_value(status).unwrap());
    let TriggerPlan::Mint { status, .. } = trigger_plan(&p, true, &cells, &[], later) else {
        panic!("expected Mint");
    };
    assert_eq!(status.requested_at, Some(now().to_rfc3339()));
    assert_eq!(status.phase, Some(TriggerPhase::Running));
}

#[test]
fn no_sources_defer_gate_clear() {
    let p = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let plan = trigger_plan(&p, true, &[], &[], now());
    let TriggerPlan::Wait { status } = &plan else {
        panic!("expected Wait, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Pending));
    assert_eq!(status.reason.as_deref(), Some(NO_SOURCES_MATCHED_REASON));
    assert_eq!(
        trigger_gate(p.spec.trigger.as_ref(), Some(status), &[]),
        TriggerGate::Clear
    );
}

#[test]
fn no_sources_hold_gate_in_progress() {
    let p = trig_policy(
        true,
        serde_json::json!({ "manual": TOKEN, "onNoSources": "Hold" }),
        serde_json::Value::Null,
    );
    let plan = trigger_plan(&p, true, &[], &[], now());
    let gate = trigger_gate(p.spec.trigger.as_ref(), Some(status_of(&plan)), &[]);
    assert_eq!(gate, TriggerGate::HeldNoSources);
    let ready =
        fold_readiness(ReadinessMode::RunOutcome, 1, &NO_RUN, &gate).expect("Hold holds Ready");
    assert_eq!(ready.outcome, io::ReadyOutcome::Reconciling);
    assert_eq!(ready.reason, TRIGGERED_RUN_IN_PROGRESS_REASON);
    assert!(
        ready.message.contains("onNoSources: Hold"),
        "{}",
        ready.message
    );
    assert!(
        !ready.message.contains("onNoSources: Defer"),
        "Defer never holds: {}",
        ready.message
    );
}

#[test]
fn wait_concurrency_holds_while_cell_in_flight() {
    let p = trig_policy(false, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p, TOKEN, &[]);
    let scheduled = run(
        "pg-20261201080000",
        SnapshotPhase::Running,
        Origin::Scheduled,
        now(),
    );
    let plan = trigger_plan(&p, true, &cells, std::slice::from_ref(&scheduled), now());
    let TriggerPlan::Wait { status } = &plan else {
        panic!("expected Wait, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Pending));
    assert_eq!(
        status.reason.as_deref(),
        Some(TRIGGER_WAITING_FOR_IN_FLIGHT_REASON)
    );
    assert_eq!(
        status.snapshots,
        vec![cells[0].name.clone()],
        "manifest frozen"
    );

    // An EARLIER token's still-running child holds the cell too (never cancelled).
    let old_cell = &cells_for(&p, "v0", &[])[0];
    let old = child(&p, "v0", old_cell, Some(SnapshotPhase::Pending));
    let plan = trigger_plan(&p, true, &cells, &[old], now());
    assert!(matches!(plan, TriggerPlan::Wait { .. }), "{plan:?}");

    // A finished or catalog row in the cell does not hold it.
    let done = run("pg-1", SnapshotPhase::Failed, Origin::Scheduled, now());
    let catalog = run("pg-2", SnapshotPhase::Discovered, Origin::Discovered, now());
    let plan = trigger_plan(&p, true, &cells, &[done, catalog], now());
    assert!(matches!(plan, TriggerPlan::Mint { .. }), "{plan:?}");
}

#[test]
fn wait_concurrency_only_holds_the_busy_cell() {
    let p = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p, TOKEN, &["a", "b"]);
    let busy = super::run_outcome::on_pvc(
        run(
            "pg-sched-a",
            SnapshotPhase::Running,
            Origin::Scheduled,
            now(),
        ),
        "a",
    );
    let TriggerPlan::Mint {
        cells: minted,
        status,
    } = trigger_plan(&p, true, &cells, &[busy], now())
    else {
        panic!("expected Mint");
    };
    assert_eq!(minted.len(), 1);
    assert!(minted[0].name.contains("-pvc-b-"), "{}", minted[0].name);
    assert_eq!(status.snapshots.len(), 2, "both cells are in the manifest");
    assert_eq!(
        status.reason.as_deref(),
        Some(TRIGGER_WAITING_FOR_IN_FLIGHT_REASON)
    );
}

#[test]
fn allow_concurrency_mints() {
    let p = trig_policy(
        false,
        serde_json::json!({ "manual": TOKEN, "concurrency": "Allow" }),
        serde_json::Value::Null,
    );
    let cells = cells_for(&p, TOKEN, &[]);
    let scheduled = run(
        "pg-20261201080000",
        SnapshotPhase::Running,
        Origin::Scheduled,
        now(),
    );
    let plan = trigger_plan(&p, true, &cells, &[scheduled], now());
    assert!(matches!(plan, TriggerPlan::Mint { .. }), "{plan:?}");
}
