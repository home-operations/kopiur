//! #887: the reconcile wrapper [`surface_child_rejection`] against a hermetic
//! apiserver — when it writes the rejection, when it clears it, and when it
//! must leave the conditions alone.

use super::child_rejected::{find, rejected};
use super::*;

use std::sync::{Arc, Mutex};

use http::StatusCode;
use kube::runtime::controller::Action;

use crate::consts::{
    CHILD_REJECTED_REASON, MOVER_LAUNCH_REJECTED_REASON, RECONCILING_CONDITION, STALLED_CONDITION,
};
use crate::error::Error;

type Log = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

fn snapshot_with(conditions: &[Condition]) -> kopiur_api::Snapshot {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": {
            "name": "snap", "namespace": "media", "generation": 3, "resourceVersion": "9",
        },
        "spec": {},
        "status": { "conditions": conditions },
    }))
    .expect("snapshot")
}

/// Run the wrapper over a pass that started on `store` and ends in `result`,
/// with `live` what a re-read returns. Returns the passed-through result and
/// the `status` of every status PATCH.
async fn surface(
    store: &kopiur_api::Snapshot,
    live: &kopiur_api::Snapshot,
    result: crate::error::Result<Action>,
) -> (crate::error::Result<Action>, Vec<serde_json::Value>) {
    surface_applying(store, live, &[], result).await
}

/// [`surface`] for a pass that successfully applies one object of each of
/// `applies` (through the same hook `io::apply` calls) before it ends.
async fn surface_applying(
    store: &kopiur_api::Snapshot,
    live: &kopiur_api::Snapshot,
    applies: &[&str],
    result: crate::error::Result<Action>,
) -> (crate::error::Result<Action>, Vec<serde_json::Value>) {
    let log: Log = Arc::default();
    let seen = log.clone();
    let live = serde_json::to_value(live).expect("json");
    let client = kopiur_testkit::routed_client("media", move |req| {
        seen.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone(), req.body.clone()));
        (StatusCode::OK, live.clone())
    });
    let pass = async {
        for kind in applies {
            crate::io::child_rejected::note_child_applied(&serde_json::json!({ "kind": kind }));
        }
        result
    };
    let out = surface_child_rejection_in_namespace(&client, store, pass).await;
    let patches = log
        .lock()
        .expect("log")
        .iter()
        .filter(|(m, p, _)| m == "PATCH" && p.ends_with("/snapshots/snap/status"))
        .map(|(_, _, b)| b.clone())
        .collect();
    (out, patches)
}

#[tokio::test]
async fn a_rejected_child_is_surfaced_as_non_terminal_stalled_and_the_error_kept() {
    let start = snapshot_with(&set_ready(
        &[],
        Some(3),
        ReadyOutcome::Reconciling,
        "Launching",
        "m",
    ));
    let (out, patches) = surface(&start, &start, Err(rejected("Job", &[]))).await;
    assert!(
        matches!(out, Err(Error::ChildRejected { .. })),
        "the pass's own error is returned: {out:?}"
    );
    assert_eq!(patches.len(), 1, "{patches:?}");
    assert_eq!(
        patches[0]["metadata"]["resourceVersion"], "9",
        "guarded write"
    );
    let conds: Vec<Condition> =
        serde_json::from_value(patches[0]["status"]["conditions"].clone()).expect("conditions");
    let stalled = find(&conds, STALLED_CONDITION);
    assert_eq!(
        (stalled.status.as_str(), stalled.reason.as_str()),
        ("True", CHILD_REJECTED_REASON)
    );
    assert_eq!(stalled.observed_generation, Some(3));
    assert!(
        stalled.message.contains("this Snapshot"),
        "{}",
        stalled.message
    );
    // Non-terminal: nothing but the one condition changes.
    assert!(patches[0]["status"].get("phase").is_none(), "{patches:?}");
    assert_eq!(find(&conds, RECONCILING_CONDITION).status, "True");

    // The rejection repeats on the next pass: nothing more is written.
    let standing = snapshot_with(&conds);
    let (_, patches) = surface(&standing, &standing, Err(rejected("Job", &[]))).await;
    assert!(patches.is_empty(), "{patches:?}");
}

fn standing_snapshot(reason: &str) -> kopiur_api::Snapshot {
    snapshot_with(
        &child_rejected_conditions(
            &set_ready(&[], Some(3), ReadyOutcome::Reconciling, "Launching", "m"),
            reason,
            "why",
            Some(3),
        )
        .expect("a transition"),
    )
}

fn ok() -> crate::error::Result<Action> {
    Ok(Action::requeue(std::time::Duration::from_secs(30)))
}

/// A pass that APPLIES a child of the rejected class clears the rejection.
#[tokio::test]
async fn a_pass_that_applies_the_rejected_child_clears_the_standing_rejection() {
    let standing = standing_snapshot(CHILD_REJECTED_REASON);
    let (out, patches) = surface_applying(&standing, &standing, &["Job"], ok()).await;
    assert!(out.is_ok());
    assert_eq!(patches.len(), 1, "{patches:?}");
    let conds: Vec<Condition> =
        serde_json::from_value(patches[0]["status"]["conditions"].clone()).expect("conditions");
    let stalled = find(&conds, STALLED_CONDITION);
    assert_eq!(
        (stalled.status.as_str(), stalled.reason.as_str()),
        ("False", "NotStalled")
    );
}

/// Re-review: a pass that only returns `Ok` is not evidence. A verify cell
/// waiting in the queue returns `Ok` without applying its Job (it may apply
/// a projected credentials Secret in its pre-flight); clearing on that
/// flapped `Stalled` once per slot hand-over.
#[tokio::test]
async fn an_ok_pass_that_did_not_apply_the_rejected_child_leaves_it_standing() {
    let standing = standing_snapshot(CHILD_REJECTED_REASON);
    let (out, patches) = surface(&standing, &standing, ok()).await;
    assert!(out.is_ok());
    assert!(patches.is_empty(), "no apply, no heal: {patches:?}");
    let (_, patches) = surface_applying(&standing, &standing, &["Secret"], ok()).await;
    assert!(
        patches.is_empty(),
        "a Secret applied is not the rejected Job accepted: {patches:?}"
    );
}

/// The spec changed since the rejection and the pass gets through: the child
/// that was rejected may never be applied again, so the rejection is cleared.
#[tokio::test]
async fn a_spec_change_clears_a_rejection_that_is_no_longer_applied() {
    let mut edited = standing_snapshot(MOVER_LAUNCH_REJECTED_REASON);
    edited.metadata.generation = Some(4);
    let (_, patches) = surface(&edited, &edited, ok()).await;
    assert_eq!(patches.len(), 1, "{patches:?}");
}

#[tokio::test]
async fn a_healthy_object_and_an_unrelated_error_write_nothing() {
    let standing = standing_snapshot(MOVER_LAUNCH_REJECTED_REASON);
    // A healthy object costs nothing: no GET, no PATCH.
    let healthy = snapshot_with(&set_ready(
        &[],
        Some(3),
        ReadyOutcome::Ready,
        "Succeeded",
        "m",
    ));
    let (_, patches) = surface_applying(&healthy, &healthy, &["Job"], ok()).await;
    assert!(patches.is_empty(), "{patches:?}");
    // Another error says nothing about the rejected object: left standing.
    let (out, patches) = surface(&standing, &standing, Err(Error::Invariant("x".into()))).await;
    assert!(matches!(out, Err(Error::Invariant(_))));
    assert!(patches.is_empty(), "{patches:?}");
}

/// Re-review: an object `Stalled` for a reason of the reconciler's own keeps
/// that verdict when a child is rejected. Nothing is written (so the two
/// writers cannot undo each other pass after pass); the error still returns.
#[tokio::test]
async fn a_rejection_does_not_overwrite_the_reconcilers_own_stalled_verdict() {
    let own = snapshot_with(&set_ready(
        &[],
        Some(3),
        ReadyOutcome::Stalled,
        "LastRunFailed",
        "three runs failed",
    ));
    let (out, patches) = surface(&own, &own, Err(rejected("Job", &[]))).await;
    assert!(matches!(out, Err(Error::ChildRejected { .. })), "{out:?}");
    assert!(patches.is_empty(), "{patches:?}");
}

/// The convergence property behind both guards, for EVERY outcome a
/// reconciler can write before its apply: after the first pass, a pass whose
/// apply is rejected again writes nothing.
#[test]
fn a_repeating_rejection_converges_whatever_the_reconciler_writes_first() {
    for outcome in [
        ReadyOutcome::Ready,
        ReadyOutcome::Reconciling,
        ReadyOutcome::Stalled,
    ] {
        let mut conditions: Vec<Condition> = Vec::new();
        let mut writes = Vec::new();
        for _pass in 0..3 {
            let mut n = 0;
            let own = set_ready(&conditions, Some(1), outcome, "OwnReason", "own message");
            if own != conditions {
                conditions = own;
                n += 1;
            }
            if let Some(next) =
                child_rejected_conditions(&conditions, CHILD_REJECTED_REASON, "why", Some(1))
            {
                conditions = next;
                n += 1;
            }
            writes.push(n);
        }
        assert_eq!(writes[1..], [0, 0], "{outcome:?}: {writes:?}");
    }
}
