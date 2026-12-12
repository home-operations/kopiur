//! `SnapshotPolicy` run outcome: the per-cell fold behind `LastRunSucceeded`,
//! and `readiness.mode: RunOutcome` gating `Ready` on it.

use super::*;

/// The single cell of a single-repo, single-source policy
/// (`status.runOutcome.cells[0]`), or `null`.
fn only_cell(status: &serde_json::Value) -> serde_json::Value {
    let cells = status
        .pointer("/runOutcome/cells")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        cells.len() <= 1,
        "a single-repo single-source policy has exactly one cell; got {status}"
    );
    cells.into_iter().next().unwrap_or(serde_json::Value::Null)
}

/// `readiness.mode: RunOutcome` turns a failed run into `Ready=False` /
/// `Stalled=True` (`LastRunFailed`), and the next successful run clears it.
///
/// Before #871 a policy whose every backup failed stayed `Ready=True`, so a
/// GitOps health check gating on it passed forever. This fails on that build at
/// the `Stalled=True` wait, and on a fold that never heals at the final
/// `Ready=True` wait.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn policy_run_outcome_gates_ready() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    Scenario::run(world.client().clone(), "gate", gates_ready_body).await;
}

async fn gates_ready_body(sc: Scenario) {
    let policies: Api<SnapshotPolicy> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let policy = sc.name("cfg");
    create_policy(
        &policies,
        &policy,
        serde_json::json!({
            "hooks": sc.failing_hook(),
            "readiness": { "mode": "RunOutcome" }
        }),
    )
    .await;

    // Before any run: Ready (no outcome to gate on), LastRunSucceeded Unknown.
    wait_status(&policies, &policy, "Ready=True before any run", |s| {
        cond_pair(s, "Ready").0 == "True" && has(s, "LastRunSucceeded", "Unknown", "NoCompletedRun")
    })
    .await;

    // 1. A failed run gates Ready under RunOutcome.
    let failed = format!("{policy}-fail");
    run_once(&snapshots, &failed, &policy, "Failed").await;
    let s = wait_status(&policies, &policy, "Stalled=True/LastRunFailed", |s| {
        has(s, "Stalled", "True", "LastRunFailed")
    })
    .await;
    assert!(
        has(&s, "LastRunSucceeded", "False", "RunFailed"),
        "the failed run must be reported on LastRunSucceeded; got {s}"
    );
    assert_eq!(
        cond_pair(&s, "Ready").0,
        "False",
        "readiness.mode RunOutcome must hold Ready=False after a failed run; got {s}"
    );
    let msg = condition_field(&s, "LastRunSucceeded", "message").unwrap_or_default();
    assert!(
        msg.contains(&failed),
        "LastRunSucceeded must name the failed Snapshot {failed}; got: {msg}"
    );
    let cell = only_cell(&s);
    assert_eq!(
        cell["snapshot"],
        failed.as_str(),
        "cell records the run: {s}"
    );
    assert_eq!(cell["verdict"], "Failed", "cell verdict: {s}");
    assert_eq!(cell["consecutiveFailures"], 1, "cell streak: {s}");

    // 2. Fix the cause (drop the hook) and run again: Ready comes back.
    policies
        .patch(
            &policy,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "hooks": null } })),
        )
        .await
        .expect("remove the failing hook");
    let ok = format!("{policy}-ok");
    run_once(&snapshots, &ok, &policy, "Succeeded").await;
    let ok_status = status_json(&snapshots, &ok).await;
    let snap_id = ok_status
        .pointer("/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !snap_id.is_empty(),
        "the healing run must be a real kopia snapshot; got {ok_status}"
    );
    let s = wait_status(
        &policies,
        &policy,
        "Ready=True after a successful run",
        |s| cond_pair(s, "Ready").0 == "True" && has(s, "LastRunSucceeded", "True", "RunSucceeded"),
    )
    .await;
    assert_ne!(
        cond_pair(&s, "Stalled").0,
        "True",
        "a successful run must clear Stalled; got {s}"
    );
    let cell = only_cell(&s);
    assert_eq!(
        cell["snapshot"],
        ok.as_str(),
        "cell advanced to the new run: {s}"
    );
    assert_eq!(cell["verdict"], "Succeeded", "cell verdict: {s}");
    assert_eq!(
        cell["consecutiveFailures"], 0,
        "a success resets the streak: {s}"
    );
}

/// Without `spec.readiness` (default `Reconciled`) the same failure is
/// REPORTED (`LastRunSucceeded=False`) but never makes the policy un-Ready —
/// the opt-in must not change anyone's existing health checks.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn reconciled_mode_unaffected() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    Scenario::run(world.client().clone(), "recon", reconciled_body).await;
}

async fn reconciled_body(sc: Scenario) {
    let policies: Api<SnapshotPolicy> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let policy = sc.name("cfg");
    create_policy(
        &policies,
        &policy,
        serde_json::json!({ "hooks": sc.failing_hook() }),
    )
    .await;
    let failed = format!("{policy}-fail");
    run_once(&snapshots, &failed, &policy, "Failed").await;

    // Ready and LastRunSucceeded are written by the same status patch, so the
    // status that first reports the failure is the one to judge Ready on.
    let s = wait_status(&policies, &policy, "LastRunSucceeded=False", |s| {
        has(s, "LastRunSucceeded", "False", "RunFailed")
    })
    .await;
    assert_eq!(
        cond_pair(&s, "Ready").0,
        "True",
        "readiness.mode Reconciled (the default) must keep Ready=True on a failed run; got {s}"
    );
    assert_ne!(
        cond_pair(&s, "Stalled"),
        ("True".to_string(), "LastRunFailed".to_string()),
        "Reconciled mode must never stall on a run outcome; got {s}"
    );
    assert_eq!(
        only_cell(&s)["verdict"],
        "Failed",
        "the fold still records it: {s}"
    );
}
