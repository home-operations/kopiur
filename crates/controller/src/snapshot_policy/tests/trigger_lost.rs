//! #871: each trigger manifest child is created at most once. The per-child
//! record (`status.trigger.children`) separates a never-created child (apply
//! it) from one that existed and vanished (lost: `Failed`, never re-run), and
//! the status merge-patch clears the previous token's keys.

use super::trigger::{TOKEN, cells_for, child, manual, now, recorded_with, status_of, trig_policy};
use super::*;
use crate::run_outcome::TriggerGate;
use crate::snapshot_policy::trigger::*;
use crate::snapshot_policy::trigger_gate::*;
use kopiur_api::expand::MintCell;
use kopiur_api::snapshot_policy::{TriggerPhase, TriggerStatus};

/// A two-cell selector token (`a`, `b`) recorded `Running` with `observed`.
fn two_cells(observed: &[(usize, &str)]) -> (SnapshotPolicy, Vec<MintCell>) {
    let p0 = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p0, TOKEN, &["a", "b"]);
    let names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    let observed: Vec<(&str, &str)> = observed.iter().map(|(i, p)| (names[*i], *p)).collect();
    let p = trig_policy(
        true,
        manual(TOKEN),
        recorded_with(TOKEN, "Running", &names, &observed),
    );
    (p, cells)
}

fn phase_of<'a>(status: &'a TriggerStatus, cell: &MintCell) -> Option<&'a TriggerPhase> {
    status.children.get(&cell.name)
}

#[test]
fn deleted_failed_child_is_not_reminted() {
    let (p, cells) = two_cells(&[(0, "Failed")]);
    let running_b = child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Running));
    let plan = trigger_plan(&p, true, &cells, &[running_b], now());
    let TriggerPlan::Track { status } = &plan else {
        panic!("a recorded-Failed child that vanished must not be re-minted: {plan:?}");
    };
    assert_eq!(phase_of(status, &cells[0]), Some(&TriggerPhase::Failed));
    assert_eq!(status.phase, Some(TriggerPhase::Running));
    // b finishes fine: the token still fails (a's failure is pinned).
    let done_b = child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Succeeded));
    let plan = trigger_plan(&p, true, &cells, &[done_b], now());
    assert_eq!(status_of(&plan).phase, Some(TriggerPhase::Failed));
}

#[test]
fn deleted_succeeded_child_is_not_reminted() {
    let (p, cells) = two_cells(&[(0, "Succeeded")]);
    let running_b = child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Running));
    let plan = trigger_plan(&p, true, &cells, &[running_b], now());
    assert!(matches!(plan, TriggerPlan::Track { .. }), "{plan:?}");
    let done_b = child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Unchanged));
    let plan = trigger_plan(&p, true, &cells, &[done_b], now());
    let status = status_of(&plan);
    assert_eq!(status.phase, Some(TriggerPhase::Succeeded));
    assert_eq!(phase_of(status, &cells[0]), Some(&TriggerPhase::Succeeded));
    assert_eq!(phase_of(status, &cells[1]), Some(&TriggerPhase::Succeeded));
}

#[test]
fn observed_running_child_deleted_fails_token_as_lost() {
    let (p, cells) = two_cells(&[(0, "Running"), (1, "Running")]);
    let done_b = child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Succeeded));
    let children = [done_b];
    let plan = trigger_plan(&p, true, &cells, &children, now());
    let TriggerPlan::Track { status } = &plan else {
        panic!("a lost child must not be re-minted: {plan:?}");
    };
    assert_eq!(phase_of(status, &cells[0]), Some(&TriggerPhase::Failed));
    assert_eq!(status.phase, Some(TriggerPhase::Failed));
    let TriggerGate::Failed(why) = trigger_gate(p.spec.trigger.as_ref(), Some(status), &children)
    else {
        panic!("expected a Failed gate");
    };
    assert!(why.contains(&cells[0].name), "{why}");
    assert!(why.contains("deleted before it finished"), "{why}");
    // A gone child may also have failed and been pruned since: say so.
    assert!(why.contains("failed, or was deleted"), "{why}");
    assert!(why.contains("its Snapshot is gone"), "{why}");
}

#[test]
fn terminating_child_counts_lost_not_running() {
    let (p, cells) = two_cells(&[(0, "Running"), (1, "Running")]);
    let going = terminating(
        child(&p, TOKEN, &cells[0], Some(SnapshotPhase::Running)),
        false,
    );
    let running_b = child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Running));
    let children = [going, running_b];
    let plan = trigger_plan(&p, true, &cells, &children, now());
    let status = status_of(&plan);
    assert_eq!(phase_of(status, &cells[0]), Some(&TriggerPhase::Failed));
    assert_eq!(status.phase, Some(TriggerPhase::Running), "b still runs");
    let TriggerGate::InProgress(what) =
        trigger_gate(p.spec.trigger.as_ref(), Some(status), &children)
    else {
        panic!("expected InProgress");
    };
    assert!(what.contains(&cells[1].name), "{what}");
    assert!(
        !what.contains(&cells[0].name),
        "a terminating child is not running: {what}"
    );
}

#[test]
fn never_observed_missing_child_is_minted() {
    let (p, cells) = two_cells(&[(0, "Running")]);
    let running_a = child(&p, TOKEN, &cells[0], Some(SnapshotPhase::Running));
    let TriggerPlan::Mint {
        cells: minted,
        status,
    } = trigger_plan(&p, true, &cells, &[running_a], now())
    else {
        panic!("expected a Mint of the never-observed child");
    };
    assert_eq!(minted, vec![cells[1].clone()]);
    assert_eq!(phase_of(&status, &cells[0]), Some(&TriggerPhase::Running));
    assert_eq!(phase_of(&status, &cells[1]), None, "recorded once seen");
}

#[test]
fn status_patch_clears_the_previous_tokens_keys() {
    let old_p = trig_policy(
        false,
        manual("v1"),
        recorded_with("v1", "Running", &["x"], &[("x", "Running")]),
    );
    let old = old_p
        .status
        .as_ref()
        .and_then(|s| s.trigger.clone())
        .unwrap();
    let mut old = old;
    old.reason = Some("WaitingForInFlightRun".into());
    let new = TriggerStatus {
        manual: Some("v2".into()),
        phase: Some(TriggerPhase::Pending),
        requested_at: Some(now().to_rfc3339()),
        ..TriggerStatus::default()
    };
    let patch = trigger_status_patch(Some(&old), &new).unwrap();
    assert_eq!(patch["snapshots"], serde_json::Value::Null, "{patch}");
    assert_eq!(patch["children"], serde_json::Value::Null, "{patch}");
    assert_eq!(patch["reason"], serde_json::Value::Null, "{patch}");
    assert_eq!(patch["manual"], serde_json::json!("v2"));

    // Same token, one child gone from the map: only that key is nulled.
    let mut next = old.clone();
    next.children.clear();
    next.children.insert("y".into(), TriggerPhase::Running);
    let patch = trigger_status_patch(Some(&old), &next).unwrap();
    assert_eq!(
        patch["children"],
        serde_json::json!({ "x": null, "y": "Running" })
    );
    // No stored status: the plain serialization.
    assert_eq!(
        trigger_status_patch(None, &new).unwrap(),
        serde_json::to_value(&new).unwrap()
    );
}
