//! #871: the `spec.trigger.manual` child naming and shape, the fan-out cap
//! refusal, and the prune hold over an in-flight manifest. The plan's
//! lifecycle tests are in `trigger.rs`, whose helpers these share.

use super::trigger::{TOKEN, cells_for, manual, now, recorded, trig_policy};
use super::*;
use crate::run_outcome::TriggerGate;
use crate::snapshot_policy::trigger::*;
use crate::snapshot_policy::trigger_gate::*;
use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::consts::TRIGGER_TOKEN_ANNOTATION;
use kopiur_api::snapshot_policy::TriggerPhase;

#[test]
fn over_the_fanout_cap_is_refused_and_final() {
    let p = trig_policy(true, manual(TOKEN), serde_json::Value::Null);
    let pvcs: Vec<String> = (0..=crate::snapshot_schedule::FANOUT_CAP)
        .map(|i| format!("p{i}"))
        .collect();
    let refs: Vec<&str> = pvcs.iter().map(String::as_str).collect();
    let cells = cells_for(&p, TOKEN, &refs);
    let plan = trigger_plan(&p, true, &cells, &[], now());
    let TriggerPlan::Refused { status } = &plan else {
        panic!("expected Refused, got {plan:?}");
    };
    assert_eq!(status.phase, Some(TriggerPhase::Failed));
    assert!(status.snapshots.is_empty());
    let TriggerGate::Failed(why) = trigger_gate(p.spec.trigger.as_ref(), Some(status), &[]) else {
        panic!("expected a Failed gate");
    };
    assert!(why.contains("400"), "{why}");
}

#[test]
fn trigger_child_name_deterministic_and_dns_valid() {
    let long_token = "t".repeat(253);
    let mut p = trig_policy(true, manual(&long_token), serde_json::Value::Null);
    p.metadata.name = Some("p".repeat(63));
    p.spec.repository = None;
    p.spec.repositories = vec![repo("nas-primary"), repo("b2-offsite")];
    let single = trig_policy(false, manual(&long_token), serde_json::Value::Null);
    let mut huge = single.clone();
    huge.metadata.name = Some("q".repeat(253));
    let all = [
        cells_for(&p, &long_token, &["data-0", "data-1"]),
        cells_for(&single, &long_token, &[]),
        cells_for(&huge, &long_token, &[]),
    ];
    for (policy, cells) in [&p, &single, &huge].into_iter().zip(&all) {
        for cell in cells {
            let name = trigger_child_name(policy, &long_token, cell);
            assert_eq!(name, cell.name, "mint_cells and the child name agree");
            assert_eq!(name, trigger_child_name(policy, &long_token, cell));
            assert!(name.len() <= 253, "{} chars", name.len());
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.'),
                "{name}"
            );
            assert!(!name.starts_with('-') && !name.ends_with('-'), "{name}");
        }
    }
    assert!(
        all[1][0].name.starts_with("pg-trigger-"),
        "{}",
        all[1][0].name
    );
    assert!(
        all[1][0]
            .name
            .ends_with(&run_hash(&single, &long_token)[..8])
    );
    assert_eq!(run_hash(&single, &long_token).len(), 64);
    // Distinct tokens give distinct names.
    assert_ne!(
        cells_for(&single, "v1", &[])[0].name,
        cells_for(&single, "v2", &[])[0].name
    );
    assert_eq!(trigger_hash("abc").len(), 64);
    assert_eq!(
        trigger_hash("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn trigger_child_carries_origin_config_token_and_default_deletion_but_no_owner() {
    let mut p = trig_policy(false, manual(TOKEN), serde_json::Value::Null);
    p.spec.default_deletion_policy = Some(kopiur_api::common::DeletionPolicy::Retain);
    let cell = &cells_for(&p, TOKEN, &[])[0];
    let c = trigger_child(&p, TOKEN, cell);
    let labels = c.metadata.labels.as_ref().unwrap();
    assert_eq!(
        labels.get(crate::consts::ORIGIN_LABEL).map(String::as_str),
        Some("manual")
    );
    assert_eq!(
        labels.get(crate::consts::CONFIG_LABEL).map(String::as_str),
        Some("pg")
    );
    assert_eq!(
        c.metadata
            .annotations
            .as_ref()
            .unwrap()
            .get(TRIGGER_TOKEN_ANNOTATION),
        Some(&run_hash(&p, TOKEN))
    );
    // NO ownerRef: garbage collection must never delete a backup behind the
    // policy's onPolicyDelete cascade (foreground delete / forced finalizer).
    assert_eq!(c.metadata.owner_references, None);
    assert_eq!(c.metadata.namespace.as_deref(), Some("ns"));
    assert_eq!(
        c.spec.policy_ref.as_ref().map(|r| r.name.as_str()),
        Some("pg")
    );
    assert_eq!(
        c.spec.deletion_policy,
        Some(kopiur_api::common::DeletionPolicy::Retain)
    );
    assert_eq!(c.spec.on_schedule_delete, None);
}

#[test]
fn prune_hold_covers_only_the_current_in_flight_manifest() {
    let running = trig_policy(
        false,
        manual(TOKEN),
        recorded(TOKEN, "Running", &["a", "b"]),
    );
    assert_eq!(trigger_prune_hold(&running), keys(&["a", "b"]));
    let done = trig_policy(false, manual(TOKEN), recorded(TOKEN, "Succeeded", &["a"]));
    assert!(trigger_prune_hold(&done).is_empty());
    let removed = trig_policy(
        false,
        serde_json::json!({}),
        recorded(TOKEN, "Running", &["a"]),
    );
    assert!(trigger_prune_hold(&removed).is_empty());
}

fn keys(ks: &[&str]) -> BTreeSet<String> {
    ks.iter().map(|k| k.to_string()).collect()
}

fn repo(name: &str) -> RepositoryRef {
    RepositoryRef {
        kind: RepositoryKind::Repository,
        name: name.into(),
        namespace: None,
    }
}
