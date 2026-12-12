//! #871: the `spec.trigger.manual` plan (pure), its child naming and shape, the
//! readiness gate it feeds, and the prune hold over an in-flight manifest.

use super::run_outcome::{policy_with, run};
use super::*;
use crate::run_outcome::{TriggerGate, fold_readiness};
use crate::snapshot_policy::trigger::*;
use crate::snapshot_policy::trigger_gate::*;
use kopiur_api::common::ReadinessMode;
use kopiur_api::consts::{
    NO_SOURCES_MATCHED_REASON, TRIGGER_WAITING_FOR_IN_FLIGHT_REASON,
    TRIGGER_WAITING_FOR_POLICY_REASON, TRIGGERED_RUN_IN_PROGRESS_REASON,
};
use kopiur_api::expand::MintCell;
use kopiur_api::snapshot::PvcTargetRef;
use kopiur_api::snapshot_policy::{TriggerPhase, TriggerStatus};

pub(super) const TOKEN: &str = "ghcr.io/acme/app:v1.2.3";

pub(super) fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap()
}

/// A policy `pg` in `ns` with `trigger` and `status.trigger` set as given.
pub(super) fn trig_policy(
    selector: bool,
    trigger: serde_json::Value,
    status: serde_json::Value,
) -> SnapshotPolicy {
    let sources = match selector {
        true => serde_json::json!([{
            "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
        }]),
        false => serde_json::json!([{ "pvc": { "name": "data" } }]),
    };
    let status = match status {
        serde_json::Value::Null => serde_json::Value::Null,
        t => serde_json::json!({ "trigger": t }),
    };
    let mut p = policy_with(sources, serde_json::Value::Null, status);
    p.spec.trigger = serde_json::from_value(trigger).unwrap();
    p.metadata.uid = Some("uid-pg".into());
    p
}

pub(super) fn manual(token: &str) -> serde_json::Value {
    serde_json::json!({ "manual": token })
}

/// The trigger cells for `policy` over the matched `pvcs` (selector) or the
/// single bare cell.
pub(super) fn cells_for(policy: &SnapshotPolicy, token: &str, pvcs: &[&str]) -> Vec<MintCell> {
    let members = match pvcs.is_empty() {
        true => None,
        false => {
            let matched = BTreeMap::from([(
                0usize,
                pvcs.iter()
                    .map(|n| PvcTargetRef {
                        namespace: "ns".into(),
                        name: (*n).into(),
                    })
                    .collect::<Vec<_>>(),
            )]);
            kopiur_api::expand::expand_sources(policy, &trigger_base_name(policy, token), &matched)
                .unwrap()
        }
    };
    trigger_cells(policy, token, members)
}

/// The trigger child of `cell` in `phase` (`None` = just created, no status).
pub(super) fn child(
    policy: &SnapshotPolicy,
    token: &str,
    cell: &MintCell,
    phase: Option<SnapshotPhase>,
) -> Snapshot {
    let mut c = trigger_child(policy, token, cell);
    if let Some(phase) = phase {
        let mut r = run("x", phase, Origin::Manual, now());
        r.metadata = c.metadata.clone();
        r.spec = c.spec.clone();
        c = r;
    }
    c
}

pub(super) fn status_of(plan: &TriggerPlan) -> &TriggerStatus {
    match plan {
        TriggerPlan::Mint { status, .. }
        | TriggerPlan::Wait { status }
        | TriggerPlan::Track { status }
        | TriggerPlan::Refused { status } => status,
        TriggerPlan::Idle => panic!("expected a status, got Idle"),
    }
}

pub(super) fn recorded(token: &str, phase: &str, snapshots: &[&str]) -> serde_json::Value {
    recorded_with(token, phase, snapshots, &[])
}

/// [`recorded`] plus `status.trigger.children` entries `(name, phase)`.
pub(super) fn recorded_with(
    token: &str,
    phase: &str,
    snapshots: &[&str],
    observed: &[(&str, &str)],
) -> serde_json::Value {
    let children: serde_json::Map<String, serde_json::Value> = observed
        .iter()
        .map(|(n, p)| (n.to_string(), serde_json::json!(p)))
        .collect();
    serde_json::json!({
        "manual": token,
        "phase": phase,
        "snapshots": snapshots,
        "children": children,
        "requestedAt": "2026-11-30T00:00:00+00:00",
    })
}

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

#[test]
fn any_failed_child_fails_token() {
    let p0 = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p0, TOKEN, &["a", "b"]);
    let names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    let p = trig_policy(true, manual(TOKEN), recorded(TOKEN, "Running", &names));
    let children = vec![
        child(&p, TOKEN, &cells[0], Some(SnapshotPhase::Succeeded)),
        child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Failed)),
    ];
    let plan = trigger_plan(&p, true, &cells, &children, now());
    let TriggerPlan::Track { status } = &plan else {
        panic!("expected Track, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Failed));
    assert_eq!(status.completed_at, Some(now().to_rfc3339()));
    let TriggerGate::Failed(why) = trigger_gate(p.spec.trigger.as_ref(), Some(status), &children)
    else {
        panic!("expected a Failed gate");
    };
    assert!(why.contains(&cells[1].name), "{why}");
    assert!(!why.contains(&cells[0].name), "{why}");
}

#[test]
fn all_succeeded_or_unchanged_succeeds() {
    let p0 = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p0, TOKEN, &["a", "b"]);
    let names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    let p = trig_policy(true, manual(TOKEN), recorded(TOKEN, "Running", &names));
    let children = vec![
        child(&p, TOKEN, &cells[0], Some(SnapshotPhase::Succeeded)),
        child(&p, TOKEN, &cells[1], Some(SnapshotPhase::Unchanged)),
    ];
    let plan = trigger_plan(&p, true, &cells, &children, now());
    let TriggerPlan::Track { status } = &plan else {
        panic!("expected Track, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Succeeded));
    assert_eq!(status.reason, None);
    assert_eq!(
        trigger_gate(p.spec.trigger.as_ref(), Some(status), &children),
        TriggerGate::Clear
    );
}

#[test]
fn running_children_keep_the_token_running() {
    let p0 = trig_policy(false, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p0, TOKEN, &[]);
    let p = trig_policy(
        false,
        manual(TOKEN),
        recorded(TOKEN, "Running", &[cells[0].name.as_str()]),
    );
    let children = vec![child(&p, TOKEN, &cells[0], None)];
    let plan = trigger_plan(&p, true, &cells, &children, now());
    let TriggerPlan::Track { status } = &plan else {
        panic!("expected Track, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Running));
    assert!(matches!(
        trigger_gate(p.spec.trigger.as_ref(), Some(status), &children),
        TriggerGate::InProgress(_)
    ));
}

#[test]
fn terminal_phase_pinned_after_children_pruned() {
    for phase in ["Succeeded", "Failed"] {
        let p = trig_policy(false, manual(TOKEN), recorded(TOKEN, phase, &["gone"]));
        let cells = cells_for(&p, TOKEN, &[]);
        assert_eq!(
            trigger_plan(&p, true, &cells, &[], now()),
            TriggerPlan::Idle,
            "{phase}"
        );
    }
    // And the gate still reads the pinned verdict with the children gone.
    let p = trig_policy(false, manual(TOKEN), recorded(TOKEN, "Failed", &["gone"]));
    let recorded = p.status.as_ref().and_then(|s| s.trigger.as_ref());
    assert!(matches!(
        trigger_gate(p.spec.trigger.as_ref(), recorded, &[]),
        TriggerGate::Failed(_)
    ));
}

#[test]
fn removing_the_token_clears_the_gate() {
    let p = trig_policy(
        false,
        serde_json::json!({}),
        recorded(TOKEN, "Failed", &["x"]),
    );
    let recorded = p.status.as_ref().and_then(|s| s.trigger.as_ref());
    assert_eq!(
        trigger_gate(p.spec.trigger.as_ref(), recorded, &[]),
        TriggerGate::Clear
    );
    assert_eq!(trigger_gate(None, recorded, &[]), TriggerGate::Clear);
}

#[test]
fn manifest_frozen_new_cell_not_added() {
    let p0 = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p0, TOKEN, &["a", "b"]);
    let p = trig_policy(
        true,
        manual(TOKEN),
        recorded(TOKEN, "Running", &[cells[0].name.as_str()]),
    );
    let children = vec![child(&p, TOKEN, &cells[0], Some(SnapshotPhase::Running))];
    let plan = trigger_plan(&p, true, &cells, &children, now());
    let TriggerPlan::Track { status } = &plan else {
        panic!("expected Track (no mint of the new cell), got {plan:?}");
    };
    assert_eq!(status.snapshots, vec![cells[0].name.clone()]);
}

#[test]
fn missing_manifest_child_remints_while_running() {
    let p0 = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p0, TOKEN, &["a", "b"]);
    let names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    let p = trig_policy(true, manual(TOKEN), recorded(TOKEN, "Running", &names));
    let children = vec![child(&p, TOKEN, &cells[0], Some(SnapshotPhase::Running))];
    let TriggerPlan::Mint {
        cells: minted,
        status,
    } = trigger_plan(&p, true, &cells, &children, now())
    else {
        panic!("expected a re-mint");
    };
    assert_eq!(minted, vec![cells[1].clone()]);
    assert_eq!(status.phase, Some(TriggerPhase::Running));
    assert_eq!(
        status.requested_at.as_deref(),
        Some("2026-11-30T00:00:00+00:00")
    );
}

#[test]
fn missing_manifest_child_whose_source_is_gone_fails_the_token() {
    let p0 = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let cells = cells_for(&p0, TOKEN, &["a", "b"]);
    let names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    let p = trig_policy(true, manual(TOKEN), recorded(TOKEN, "Running", &names));
    let children = vec![child(&p, TOKEN, &cells[0], Some(SnapshotPhase::Succeeded))];
    // PVC `b` no longer matches: its cell cannot be re-minted.
    let plan = trigger_plan(&p, true, &cells[..1], &children, now());
    let TriggerPlan::Track { status } = &plan else {
        panic!("expected Track, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Failed));
    // While parked, a missing child just waits (no cell set to judge against).
    let plan = trigger_plan(&p, false, &[], &children, now());
    assert_eq!(status_of(&plan).phase, Some(TriggerPhase::Running));
}
