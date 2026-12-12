//! `SnapshotSchedule` run outcome: the consecutive-failed-slot streak and
//! `status.lastCompletedRun`, and that pruning the failed child (history limit
//! `0`) never heals the recorded failure.

use super::*;

/// A schedule whose `runOnCreate` slot fails, with `failedJobsHistoryLimit: 0`:
///
/// - `status.lastCompletedRun` records the slot as `Failed`, naming the child;
/// - the failed child is then pruned (limit `0`) — but only AFTER the outcome
///   was recorded, so `consecutiveFailures >= 1` and `LastRunSucceeded=False`
///   survive the prune;
/// - under `readiness.mode: RunOutcome` the schedule is `Stalled`
///   (`LastRunFailed`).
///
/// A streak recomputed from the surviving children (the pre-#871 shape) reads
/// 0 failures once the child is gone; this test fails on that at the
/// post-prune assertions.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn schedule_streak_is_real() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    ensure_run_outcome_world(&client).await;
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let sfx = run_suffix();
    let policy = format!("e2e-runout-sched-cfg-{sfx}");
    let schedule = format!("e2e-runout-sched-{sfx}");
    create_policy(
        &policies,
        &policy,
        serde_json::json!({ "hooks": failing_hook() }),
    )
    .await;
    // The runOnCreate slot fires now; the cron's next regular slot is January
    // 1st, so no later slot fires while the test runs. (Should a fresh
    // schedule ever fire its first slot in addition, that is one more failed
    // slot — every assertion below holds for a streak of one or more.)
    let sched = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": schedule, "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": policy },
            "schedule": { "cron": "0 0 1 1 *", "runOnCreate": true },
            "failedJobsHistoryLimit": 0,
            "readiness": { "mode": "RunOutcome" }
        }
    });
    schedules
        .create(&PostParams::default(), &cr::<SnapshotSchedule>(sched))
        .await
        .expect("create SnapshotSchedule");

    // 1. The slot completes Failed and names its child.
    let s = wait_status(
        &schedules,
        &schedule,
        "lastCompletedRun.verdict=Failed",
        |s| {
            s.pointer("/lastCompletedRun/verdict")
                .and_then(|v| v.as_str())
                == Some("Failed")
        },
    )
    .await;
    let run = s["lastCompletedRun"].clone();
    assert_eq!(run["failed"], 1, "one failed child in the slot: {s}");
    assert_eq!(run["succeeded"], 0, "no succeeded child in the slot: {s}");
    assert!(
        run["at"].as_str().is_some_and(|a| !a.is_empty())
            && run["completedAt"].as_str().is_some_and(|a| !a.is_empty()),
        "lastCompletedRun pins the slot and its completion time: {s}"
    );
    let child = run
        .pointer("/failedSnapshots/0")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("lastCompletedRun must name the failed Snapshot: {s}"))
        .to_string();
    let child_status = status_json(&snapshots, &child).await;
    assert!(
        child_status.is_null()
            || child_status.get("phase").and_then(|p| p.as_str()) == Some("Failed"),
        "the named child is the Failed run (or already pruned); got {child_status}"
    );

    // 2. failedJobsHistoryLimit: 0 prunes the failed child.
    wait_until(
        &format!("failed child {child} pruned (failedJobsHistoryLimit: 0)"),
        default_timeout(),
        poll_interval(),
        || async { Ok(snapshots.get_opt(&child).await?.is_none().then_some(())) },
    )
    .await
    .expect("the failed child should be pruned at failedJobsHistoryLimit 0");

    // 3. The recorded outcome survives the prune. Give the schedule a few
    //    reconciles after the prune (the child's deletion re-triggers it) so a
    //    regression that re-derives the streak from the survivors shows here.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let s = status_json(&schedules, &schedule).await;
    let streak = s
        .get("consecutiveFailures")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    assert!(
        streak >= 1,
        "consecutiveFailures must survive the failed child's prune; got {s}"
    );
    assert!(
        has(&s, "LastRunSucceeded", "False", "RunFailed"),
        "LastRunSucceeded must stay False after the prune; got {s}"
    );
    assert_eq!(
        s.pointer("/lastCompletedRun/verdict")
            .and_then(|v| v.as_str()),
        Some("Failed"),
        "lastCompletedRun must keep the failed slot; got {s}"
    );
    assert!(
        has(&s, "Stalled", "True", "LastRunFailed"),
        "readiness.mode RunOutcome must stall the schedule on its failed slot; got {s}"
    );
    assert_eq!(
        cond_pair(&s, "Ready").0,
        "False",
        "readiness.mode RunOutcome must hold Ready=False; got {s}"
    );
}
