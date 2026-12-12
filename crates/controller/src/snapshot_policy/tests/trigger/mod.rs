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

/// [`recorded`] plus `status.trigger.children` entries `(name, phase)`. Carries
/// the `hash` the token's first pass on a fresh policy records.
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
    let fresh = trig_policy(false, manual(token), serde_json::Value::Null);
    serde_json::json!({
        "manual": token,
        "hash": run_hash(&fresh, token),
        "phase": phase,
        "snapshots": snapshots,
        "children": children,
        "requestedAt": "2026-11-30T00:00:00+00:00",
    })
}

mod outcome;
mod plan;
mod refused;
mod reuse;
