//! The token after its children run: failure, success, pinned phases, gate
//! removal and the frozen manifest.

use super::*;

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
