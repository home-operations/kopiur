use super::*;
use crate::common::{PhaseLabel, RunVerdict};

#[test]
fn trigger_defaults() {
    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         trigger: { manual: \"ghcr.io/a:1.2\" }\n",
    );
    let t = spec.trigger.as_ref().unwrap();
    assert_eq!(t.manual.as_deref(), Some("ghcr.io/a:1.2"));
    assert_eq!(t.on_no_sources, OnNoSources::Defer);
    assert_eq!(t.concurrency, TriggerConcurrency::Wait);
    // Re-serialized, the defaults are materialized on the wire.
    assert_eq!(
        serde_json::to_value(&spec).unwrap()["trigger"],
        serde_json::json!({
            "manual": "ghcr.io/a:1.2",
            "onNoSources": "Defer",
            "concurrency": "Wait",
        })
    );
}

#[test]
fn trigger_schema_materializes_defaults() {
    let json = serde_json::to_value(SnapshotPolicy::crd()).unwrap();
    let t = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["trigger"]["properties"];
    assert_eq!(t["onNoSources"]["default"], serde_json::json!("Defer"));
    assert_eq!(t["concurrency"]["default"], serde_json::json!("Wait"));
}

#[test]
fn trigger_status_completed_at_serializes_null() {
    let st = TriggerStatus {
        manual: Some("v1".into()),
        phase: Some(TriggerPhase::Running),
        snapshots: vec!["p-trigger-0123abcd".into()],
        requested_at: Some("2026-12-11T00:00:00Z".into()),
        ..Default::default()
    };
    let wire = serde_json::to_value(&st).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({
            "manual": "v1",
            "phase": "Running",
            "snapshots": ["p-trigger-0123abcd"],
            "requestedAt": "2026-12-11T00:00:00Z",
            "completedAt": null,
        })
    );
    // Absent key and explicit null both decode to None.
    let back: TriggerStatus = serde_json::from_value(wire).unwrap();
    assert_eq!(back, st);
    let absent: TriggerStatus = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(absent.completed_at, None);
}

#[test]
fn trigger_phase_unknown_round_trips() {
    let p: TriggerPhase = serde_json::from_value(serde_json::json!("Exploded")).unwrap();
    assert_eq!(p, TriggerPhase::Unknown("Exploded".into()));
    assert_eq!(serde_json::to_value(&p).unwrap(), "Exploded");
    assert!(!p.is_terminal());
    assert_eq!(
        TriggerPhase::canonical(),
        vec!["Pending", "Running", "Succeeded", "Failed"]
    );
}

#[test]
fn trigger_phase_terminality_is_exhaustive() {
    for (p, terminal) in [
        (TriggerPhase::Pending, false),
        (TriggerPhase::Running, false),
        (TriggerPhase::Succeeded, true),
        (TriggerPhase::Failed, true),
    ] {
        assert_eq!(p.is_terminal(), terminal, "{}", p.label());
    }
}

#[test]
fn policy_status_run_outcome_round_trips() {
    let status = SnapshotPolicyStatus {
        run_outcome: Some(PolicyRunOutcome {
            cells: vec![CellOutcome {
                key: "#0123456789ab".into(),
                last_terminal_at: "2026-12-11T01:00:00Z".into(),
                verdict: RunVerdict::Failed,
                consecutive_failures: 2,
                snapshot: "p-20261211010000".into(),
            }],
            folded_at: Some("2026-12-11T01:05:00Z".into()),
        }),
        ..Default::default()
    };
    let wire = serde_json::to_value(&status).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({
            "runOutcome": { "cells": [ {
                "key": "#0123456789ab",
                "lastTerminalAt": "2026-12-11T01:00:00Z",
                "verdict": "Failed",
                "consecutiveFailures": 2,
                "snapshot": "p-20261211010000",
            } ], "foldedAt": "2026-12-11T01:05:00Z" }
        })
    );
    let back: SnapshotPolicyStatus = serde_json::from_value(wire).unwrap();
    assert_eq!(back, status);
    // An empty status stays empty on the wire: neither new field is emitted.
    assert_eq!(
        serde_json::to_value(SnapshotPolicyStatus::default()).unwrap(),
        serde_json::json!({})
    );
}
