//! The `RunOutcomes` check: `LastRunSucceeded=False` on a schedule, policy or
//! maintenance, and a policy's in-force manual trigger that `Failed`.

use super::*;

use kopiur_api::Maintenance;

fn last_run(status: &str, message: &str) -> serde_json::Value {
    condition(
        kopiur_api::consts::LAST_RUN_SUCCEEDED_CONDITION,
        status,
        "R",
        message,
    )
}

fn schedule_with(conditions: Vec<serde_json::Value>) -> SnapshotSchedule {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotSchedule",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": { "policyRef": { "name": "nightly" }, "schedule": { "cron": "0 2 * * *" } },
        "status": { "conditions": conditions },
    }))
    .expect("schedule fixture")
}

fn maintenance_with(conditions: Vec<serde_json::Value>) -> Maintenance {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Maintenance",
        "metadata": { "name": "nas", "namespace": "media" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "schedule": { "quick": { "cron": "0 * * * *" }, "full": { "cron": "0 4 * * 0" } },
            "ownership": { "owner": "kopiur/repository/media/nas" },
        },
        "status": { "conditions": conditions },
    }))
    .expect("maintenance fixture")
}

/// A policy whose spec carries `spec_token` (absent: no trigger), under
/// `mode`, with a recorded trigger run for `deploy-v2` in `phase`.
fn triggered_policy(spec_token: Option<&str>, mode: &str, phase: &str) -> SnapshotPolicy {
    let mut spec = serde_json::json!({
        "repository": { "name": "nas" },
        "sources": [ { "pvc": { "name": "data" } } ],
        "readiness": { "mode": mode },
    });
    if let Some(token) = spec_token {
        spec["trigger"] = serde_json::json!({ "manual": token });
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": spec,
        "status": {
            "trigger": { "manual": "deploy-v2", "phase": phase, "reason": "1 of 1 Snapshot failed" },
            "conditions": [ last_run("True", "ok") ],
        },
    }))
    .expect("policy fixture")
}

fn run_work() -> Work {
    work(Vec::new(), Vec::new())
}

#[test]
fn doctor_flags_failed_last_run() {
    let mut w = run_work();
    w.schedules = vec![schedule_with(vec![last_run(
        "False",
        "1 of 1 Snapshot failed: nightly-20260611020000",
    )])];
    w.maintenances = vec![maintenance_with(vec![last_run(
        "False",
        "the latest full maintenance run failed",
    )])];
    let (outcome, objects) = run_outcomes(&w);
    let (what, why, fix) = fail_parts(&outcome);
    assert!(what.contains("snapshotschedule media/nightly"), "{what}");
    assert!(what.contains("nightly-20260611020000"), "{what}");
    assert!(what.contains("maintenance media/nas"), "{what}");
    assert!(why.contains("RunOutcome"), "{why}");
    assert!(fix.contains("kubectl describe"), "{fix}");
    let kinds: Vec<FindingKind> = objects.iter().map(|o| o.kind).collect();
    assert_eq!(
        kinds,
        [FindingKind::SnapshotSchedule, FindingKind::Maintenance]
    );
    assert!(
        objects
            .iter()
            .all(|o| o.severity == FindingSeverity::Fail && o.fix.is_some()),
        "{objects:?}"
    );
}

#[test]
fn doctor_flags_failed_trigger() {
    let mut w = run_work();
    w.policies = vec![triggered_policy(Some("deploy-v2"), "RunOutcome", "Failed")];
    let (outcome, objects) = run_outcomes(&w);
    let (what, _, fix) = fail_parts(&outcome);
    assert!(what.contains("snapshotpolicy media/nightly"), "{what}");
    assert!(what.contains("deploy-v2"), "{what}");
    assert!(what.contains("1 of 1 Snapshot failed"), "{what}");
    assert!(fix.contains("spec.trigger.manual"), "{fix}");
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].kind, FindingKind::SnapshotPolicy);
    assert!(
        objects[0]
            .fix
            .as_deref()
            .is_some_and(|f| f.contains("new token")),
        "{objects:?}"
    );
}

#[test]
fn a_failed_trigger_only_warns_while_it_does_not_gate_ready() {
    let mut w = run_work();
    w.policies = vec![triggered_policy(Some("deploy-v2"), "Reconciled", "Failed")];
    let (outcome, objects) = run_outcomes(&w);
    let Outcome::Warn(msg) = outcome else {
        panic!("Reconciled mode: a failed trigger is reported, not red: {outcome:?}");
    };
    assert!(msg.contains("deploy-v2"), "{msg}");
    assert_eq!(objects[0].severity, FindingSeverity::Warn);
}

#[test]
fn a_superseded_or_removed_trigger_is_history() {
    for spec_token in [None, Some("deploy-v3")] {
        let mut w = run_work();
        w.policies = vec![triggered_policy(spec_token, "RunOutcome", "Failed")];
        let (outcome, objects) = run_outcomes(&w);
        assert!(
            matches!(outcome, Outcome::Pass),
            "{spec_token:?}: {outcome:?}"
        );
        assert!(objects.is_empty());
    }
}

#[test]
fn an_unknown_trigger_phase_asks_for_a_plugin_upgrade() {
    let mut w = run_work();
    w.policies = vec![triggered_policy(
        Some("deploy-v2"),
        "RunOutcome",
        "Exploded",
    )];
    let (outcome, _) = run_outcomes(&w);
    let Outcome::Warn(msg) = outcome else {
        panic!("an unreadable phase must not read as healthy: {outcome:?}");
    };
    assert!(msg.contains("Exploded"), "{msg}");
    assert!(msg.contains("upgrade"), "{msg}");
}

#[test]
fn doctor_quiet_when_healthy() {
    let mut w = run_work();
    w.schedules = vec![
        schedule_with(vec![last_run("True", "ok")]),
        schedule_with(vec![last_run("Unknown", "no run has completed yet")]),
        schedule_with(Vec::new()),
    ];
    w.maintenances = vec![maintenance_with(vec![last_run("True", "ok")])];
    w.policies = vec![triggered_policy(
        Some("deploy-v2"),
        "RunOutcome",
        "Succeeded",
    )];
    let (outcome, objects) = run_outcomes(&w);
    assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
    assert!(objects.is_empty(), "{objects:?}");
}

#[test]
fn an_unlistable_maintenance_degrades_only_the_run_outcomes_check() {
    let mut w = run_work();
    w.degraded
        .push((WorkKind::Maintenances, forbidden("maintenances")));
    let checks = work_checks(&w, &params_for(None), now());
    let ids: Vec<DoctorCheck> = checks.iter().map(|c| c.check).collect();
    assert_eq!(
        ids,
        [
            DoctorCheck::NoStuckWork,
            DoctorCheck::RecentFailures,
            DoctorCheck::RunOutcomes
        ]
    );
    assert!(matches!(checks[0].outcome, Outcome::Pass), "{checks:?}");
    assert!(matches!(checks[1].outcome, Outcome::Pass), "{checks:?}");
    assert_eq!(
        checks[2].denied,
        vec![Denial::new("list", "maintenances", None)]
    );
    assert!(matches!(checks[2].outcome, Outcome::NotPermitted(_)));
}

/// A RunOutcome policy whose in-force trigger `deploy-v2` failed with the
/// given `children`, and whose `LastRunSucceeded=False` comes from the cells
/// whose latest run is `failing_cells`.
fn failed_trigger_policy(children: serde_json::Value, failing_cells: &[&str]) -> SnapshotPolicy {
    let cells: Vec<serde_json::Value> = failing_cells
        .iter()
        .enumerate()
        .map(|(i, snap)| {
            serde_json::json!({ "key": format!("k{i}"), "lastTerminalAt": "2026-06-11T02:00:00Z",
                "verdict": "Failed", "consecutiveFailures": 1, "snapshot": snap })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": {
            "repository": { "name": "nas" },
            "sources": [ { "pvc": { "name": "data" } } ],
            "readiness": { "mode": "RunOutcome" },
            "trigger": { "manual": "deploy-v2" },
        },
        "status": {
            "trigger": { "manual": "deploy-v2", "phase": "Failed", "reason": "TriggeredRunFailed",
                         "children": children },
            "runOutcome": { "cells": cells },
            "conditions": [ last_run("False", "cells failed") ],
        },
    }))
    .expect("policy fixture")
}

#[test]
fn a_failed_trigger_names_its_failed_snapshots_not_a_reason_code() {
    let mut w = run_work();
    w.policies = vec![failed_trigger_policy(
        serde_json::json!({ "nightly-trigger-a": "Failed", "nightly-trigger-b": "Succeeded" }),
        &["nightly-trigger-a"],
    )];
    let (outcome, objects) = run_outcomes(&w);
    let (what, _, _) = fail_parts(&outcome);
    assert!(what.contains("nightly-trigger-a"), "{what}");
    assert!(!what.contains("nightly-trigger-b"), "{what}");
    assert!(!what.contains("TriggeredRunFailed"), "{what}");
    // The trigger finding already covers the only failing cell: one finding.
    assert_eq!(objects.len(), 1, "{objects:?}");
    assert!(objects[0].message.contains("manual trigger"), "{objects:?}");
}

#[test]
fn a_failing_cell_outside_the_trigger_is_still_reported() {
    let mut w = run_work();
    w.policies = vec![failed_trigger_policy(
        serde_json::json!({ "nightly-trigger-a": "Failed" }),
        &["nightly-trigger-a", "nightly-20260611020000"],
    )];
    let (_, objects) = run_outcomes(&w);
    assert_eq!(objects.len(), 2, "{objects:?}");
}

/// The regression: under the DEFAULT `Reconciled` mode the trigger finding is
/// only a Warn, so it must not stand in for (and so downgrade) the policy's
/// always-Fail `LastRunSucceeded=False` finding.
#[test]
fn reconciled_mode_keeps_the_last_run_fail_beside_a_covering_trigger_warn() {
    let mut policy = failed_trigger_policy(
        serde_json::json!({ "nightly-trigger-a": "Failed" }),
        &["nightly-trigger-a"],
    );
    policy.spec.readiness = None;
    let mut w = run_work();
    w.policies = vec![policy];
    let (outcome, objects) = run_outcomes(&w);
    assert!(matches!(outcome, Outcome::Fail { .. }), "{outcome:?}");
    assert!(
        objects.iter().any(
            |o| o.severity == FindingSeverity::Fail && o.message.starts_with("last run failed")
        ),
        "{objects:?}"
    );
    assert!(
        objects
            .iter()
            .any(|o| o.severity == FindingSeverity::Warn && o.message.contains("manual trigger")),
        "{objects:?}"
    );
}

#[test]
fn run_outcome_mode_reports_the_covered_failure_once_as_a_trigger_fail() {
    let mut w = run_work();
    w.policies = vec![failed_trigger_policy(
        serde_json::json!({ "nightly-trigger-a": "Failed" }),
        &["nightly-trigger-a"],
    )];
    let (outcome, objects) = run_outcomes(&w);
    assert!(matches!(outcome, Outcome::Fail { .. }), "{outcome:?}");
    assert_eq!(objects.len(), 1, "{objects:?}");
    assert_eq!(objects[0].severity, FindingSeverity::Fail);
    assert!(objects[0].message.contains("manual trigger"), "{objects:?}");
}
