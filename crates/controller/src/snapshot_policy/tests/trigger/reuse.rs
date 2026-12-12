//! A run is identified by its request, not by its token value: setting a value
//! that was used before (`v1`, `v2`, then `v1` again — an image-tag rollback)
//! is a new request and must take a new backup. Child names used to be a pure
//! function of the token, so the earlier run's surviving Snapshot was adopted
//! by name and the token read `Succeeded` at once with no backup taken.

use super::*;
use kopiur_api::consts::TRIGGER_TOKEN_ANNOTATION;

/// `status.trigger` as the run for `token` left it, finished at `requested`.
fn finished(policy: &SnapshotPolicy, token: &str, requested: &str) -> serde_json::Value {
    let cells = cells_for(policy, token, &[]);
    serde_json::json!({
        "manual": token,
        "hash": run_hash(policy, token),
        "phase": "Succeeded",
        "snapshots": [cells[0].name],
        "children": { cells[0].name.as_str(): "Succeeded" },
        "requestedAt": requested,
        "completedAt": requested,
    })
}

#[test]
fn a_token_value_used_before_starts_a_new_run() {
    // v1 runs on a fresh policy and leaves a Succeeded Snapshot behind.
    let first = trig_policy(false, manual("v1"), serde_json::Value::Null);
    let old_cells = cells_for(&first, "v1", &[]);
    let old_child = child(&first, "v1", &old_cells[0], Some(SnapshotPhase::Succeeded));

    // v2 ran in between; the spec is now rolled back to v1.
    let on_v2 = trig_policy(false, manual("v2"), serde_json::Value::Null);
    let rolled_back = trig_policy(
        false,
        manual("v1"),
        finished(&on_v2, "v2", "2026-11-30T12:00:00+00:00"),
    );
    let cells = cells_for(&rolled_back, "v1", &[]);
    assert_ne!(
        cells[0].name, old_cells[0].name,
        "the rollback's Snapshot must not share the first v1 run's name"
    );

    let plan = trigger_plan(&rolled_back, true, &cells, &[old_child], now());
    let TriggerPlan::Mint {
        cells: minted,
        status,
    } = &plan
    else {
        panic!("the rollback must take a new backup, got {plan:?}");
    };
    assert_eq!(minted, &cells);
    assert_eq!(status.phase, Some(TriggerPhase::Running));
    assert_eq!(status.snapshots, vec![cells[0].name.clone()]);
    assert_eq!(status.hash, Some(run_hash(&rolled_back, "v1")));
    let stamped = trigger_child(&rolled_back, "v1", &cells[0]);
    assert_eq!(
        stamped.annotations().get(TRIGGER_TOKEN_ANNOTATION),
        status.hash.as_ref(),
        "the child carries the run's hash"
    );
    assert!(cells[0].name.ends_with(&status.hash.as_ref().unwrap()[..8]));
}

/// The hash is recorded on the first pass and read back afterwards, so the
/// names stay put once `status.trigger` moves on from the previous token —
/// and before that write lands, a retried pass derives the same hash.
#[test]
fn a_run_keeps_its_hash_once_recorded() {
    let on_v2 = trig_policy(false, manual("v2"), serde_json::Value::Null);
    let prev = finished(&on_v2, "v2", "2026-11-30T12:00:00+00:00");
    let fresh = trig_policy(false, manual("v1"), prev.clone());
    let retried = trig_policy(false, manual("v1"), prev);
    assert_eq!(run_hash(&fresh, "v1"), run_hash(&retried, "v1"));

    let cells = cells_for(&fresh, "v1", &[]);
    let plan = trigger_plan(&fresh, true, &cells, &[], now());
    let written = serde_json::to_value(status_of(&plan)).unwrap();
    let next = trig_policy(false, manual("v1"), written);
    assert_eq!(run_hash(&next, "v1"), run_hash(&fresh, "v1"));
    assert_eq!(cells_for(&next, "v1", &[]), cells);

    // Its own child, finished, completes the run.
    let done = child(&next, "v1", &cells[0], Some(SnapshotPhase::Succeeded));
    let plan = trigger_plan(&next, true, &cells, &[done], now());
    assert_eq!(status_of(&plan).phase, Some(TriggerPhase::Succeeded));
}

/// Each later use of the same value is a new request again.
#[test]
fn every_reuse_of_a_value_gets_its_own_hash() {
    let on_v2 = trig_policy(false, manual("v2"), serde_json::Value::Null);
    let second = trig_policy(
        false,
        manual("v1"),
        finished(&on_v2, "v2", "2026-11-30T12:00:00+00:00"),
    );
    let third = trig_policy(
        false,
        manual("v1"),
        finished(&on_v2, "v2", "2026-11-30T18:00:00+00:00"),
    );
    assert_ne!(run_hash(&second, "v1"), run_hash(&third, "v1"));
}

/// A policy deleted and re-created under the same name (a new UID) with the
/// same token must not adopt the Snapshots its predecessor's
/// `onPolicyDelete: Retain` left behind.
#[test]
fn a_recreated_policy_does_not_reuse_its_predecessors_run() {
    let before = trig_policy(false, manual("v1"), serde_json::Value::Null);
    let mut after = before.clone();
    after.metadata.uid = Some("uid-recreated".into());
    assert_ne!(run_hash(&before, "v1"), run_hash(&after, "v1"));
    assert_ne!(
        cells_for(&before, "v1", &[])[0].name,
        cells_for(&after, "v1", &[])[0].name
    );
}

/// A run recorded by a build from before the hash existed keeps the names it
/// was given (the bare SHA-256 of the token), so an operator upgrade in the
/// middle of a run does not lose track of its Snapshots.
#[test]
fn a_run_recorded_without_a_hash_keeps_its_token_hash() {
    let p = trig_policy(
        false,
        manual("v1"),
        serde_json::json!({
            "manual": "v1",
            "phase": "Running",
            "snapshots": ["pg-trigger-x"],
            "requestedAt": "2026-11-30T00:00:00+00:00",
        }),
    );
    assert_eq!(run_hash(&p, "v1"), trigger_hash("v1"));
}

/// `status.trigger.hash` is a plain string in the CRD, so a hand-edited or
/// corrupted value can be anything. A value that is not 64 lowercase hex
/// characters must never be sliced into a name (too short, or a multi-byte
/// character across the 8-byte cut, panics the reconcile). It is replaced by
/// a well-formed hash that matches none of the run's children, so the run
/// ends `Failed` instead of adopting anything.
#[test]
fn a_malformed_recorded_hash_is_never_used_or_sliced() {
    for bad in [
        "abc",
        "",
        "ééééé",
        &"A".repeat(64),
        &"g".repeat(64),
        &"a".repeat(65),
    ] {
        let p = trig_policy(
            false,
            manual("v1"),
            serde_json::json!({
                "manual": "v1",
                "hash": bad,
                "phase": "Running",
                "snapshots": ["pg-trigger-x"],
                "requestedAt": "2026-11-30T00:00:00+00:00",
            }),
        );
        let hash = run_hash(&p, "v1");
        assert_eq!(hash.len(), 64, "{bad:?} -> {hash}");
        assert!(
            hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{bad:?} -> {hash}"
        );
        assert_ne!(hash, bad);
        assert_ne!(hash, trigger_hash("v1"), "never the pre-hash names either");
        let cells = cells_for(&p, "v1", &[]);
        assert!(cells[0].name.ends_with(&hash[..8]));
        // The recorded manifest child cannot be found under it: the run fails.
        let plan = trigger_plan(&p, true, &cells, &[], now());
        assert_eq!(
            status_of(&plan).phase,
            Some(TriggerPhase::Failed),
            "{bad:?}"
        );
    }
}
