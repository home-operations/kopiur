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
/// post-prune assertions, which are taken from a status the controller wrote
/// for a generation bumped only after the prune.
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
    Scenario::run(world.client().clone(), "sched", streak_body).await;
}

async fn streak_body(sc: Scenario) {
    let policies: Api<SnapshotPolicy> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);

    let policy = sc.name("cfg");
    let schedule = sc.name("sched");
    create_policy(
        &policies,
        &policy,
        serde_json::json!({ "hooks": sc.failing_hook() }),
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

    // 3. The recorded outcome survives the prune. A deterministic witness
    //    that the schedule fully reconciled (and wrote status) AFTER the child
    //    was gone: bump metadata.generation with a harmless spec edit and wait
    //    for status.observedGeneration to catch up.
    let s = reconcile_witness(&schedules, &schedule).await;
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

/// Bump `schedule`'s `metadata.generation` (a harmless
/// `startingDeadlineSeconds` edit) and wait until `status.observedGeneration`
/// equals it: proof a full reconcile ran and wrote status after this call.
/// Returns that status.
async fn reconcile_witness(api: &Api<SnapshotSchedule>, schedule: &str) -> serde_json::Value {
    let bumped = api
        .patch(
            schedule,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "schedule": { "startingDeadlineSeconds": 300 } }
            })),
        )
        .await
        .expect("bump the schedule's generation");
    let generation = bumped
        .metadata
        .generation
        .expect("a CR carries metadata.generation");
    wait_status(
        api,
        schedule,
        &format!("status.observedGeneration == {generation}"),
        |s| s.get("observedGeneration").and_then(|g| g.as_i64()) == Some(generation),
    )
    .await
}

/// The literal #871 regression: the FIRE path wrote `consecutiveFailures: 0`,
/// so a slot firing after a recorded failure reset the streak. Every minute
/// fires (plus `runOnCreate` now) and each slot fails on the hook. Once a slot
/// SCHEDULED after the first failure was recorded has completed, the streak
/// must be at least 2. A fire path that zeroes the streak leaves it at 1
/// after that slot's fold and fails here.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn schedule_fire_keeps_streak() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    Scenario::run(world.client().clone(), "fire", fire_keeps_streak_body).await;
}

async fn fire_keeps_streak_body(sc: Scenario) {
    let policies: Api<SnapshotPolicy> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let policy = sc.name("cfg");
    let schedule = sc.name("sched");
    create_policy(
        &policies,
        &policy,
        serde_json::json!({ "hooks": sc.failing_hook() }),
    )
    .await;
    let sched = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": schedule, "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": policy },
            "schedule": { "cron": "* * * * *", "runOnCreate": true }
        }
    });
    schedules
        .create(&PostParams::default(), &cr::<SnapshotSchedule>(sched))
        .await
        .expect("create SnapshotSchedule");

    // (a) The first failed slot is RECORDED: lastCompletedRun Failed with a
    //     streak of at least 1. Its completedAt is the watermark below.
    let first = wait_status(&schedules, &schedule, "a first failed slot recorded", |s| {
        s.pointer("/lastCompletedRun/verdict")
            .and_then(|v| v.as_str())
            == Some("Failed")
            && s.get("consecutiveFailures").and_then(|v| v.as_i64()) >= Some(1)
    })
    .await;
    let recorded_at = rfc3339(&first, "/lastCompletedRun/completedAt");

    // (b) A slot SCHEDULED after that failure was recorded fires and fails —
    //     this is the fire-after-recorded-failure path, not two slots racing
    //     each other on creation. The next minute boundary is at most 60s out;
    //     240s bounds it with room for a slow node.
    let waited = wait_until(
        &format!("{schedule}: a slot after {recorded_at} completes"),
        Duration::from_secs(240),
        poll_interval(),
        || async {
            let s = status_json(&schedules, &schedule).await;
            let later = s
                .pointer("/lastCompletedRun/at")
                .and_then(|v| v.as_str())
                .and_then(|a| chrono::DateTime::parse_from_rfc3339(a).ok())
                .is_some_and(|a| a > recorded_at);
            Ok(later.then_some(s))
        },
    )
    .await;
    let s = match waited {
        Ok(s) => s,
        Err(e) => {
            let last = status_json(&schedules, &schedule).await;
            panic!("no slot fired after the recorded failure: {e}; last status: {last}")
        }
    };
    let streak = s
        .get("consecutiveFailures")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    assert!(
        streak >= 2,
        "a slot fired after a recorded failure must extend the streak, not reset it \
         (#871: the fire path wrote consecutiveFailures: 0); got {s}"
    );
    assert!(
        has(&s, "LastRunSucceeded", "False", "RunFailed"),
        "LastRunSucceeded reports the failing slots; got {s}"
    );
    assert_eq!(
        s.pointer("/lastCompletedRun/verdict")
            .and_then(|v| v.as_str()),
        Some("Failed"),
        "lastCompletedRun is the latest failed slot; got {s}"
    );
}

/// The RFC3339 instant at JSON `pointer` in `status`; panics with the status.
fn rfc3339(status: &serde_json::Value, pointer: &str) -> chrono::DateTime<chrono::FixedOffset> {
    status
        .pointer(pointer)
        .and_then(|v| v.as_str())
        .and_then(|a| chrono::DateTime::parse_from_rfc3339(a).ok())
        .unwrap_or_else(|| panic!("status{pointer} must be an RFC3339 instant: {status}"))
}
