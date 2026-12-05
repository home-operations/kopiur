//! #829: adding `afterSnapshot` hooks to a policy must never fire them for a
//! Snapshot that had already finished without them.

use super::*;
use kube::api::{Patch, PatchParams};

/// The reporter's sequence, end to end against a live operator:
///
/// 1. a policy with NO hooks runs a Snapshot to `Succeeded` — it must pin
///    `status.hooks.postPlan: NotArmed`;
/// 2. the policy gains an `afterSnapshot` `httpRequest` hook aimed at the
///    `Need::HttpEcho` receiver, carrying a marker header unique to this test;
/// 3. the old Snapshot is nudged (an annotation write → a fresh reconcile, the
///    reconcile that used to fire the stray hook);
/// 4. a NEW Snapshot runs as the positive control: its hook MUST fire, which
///    proves the hook works and gives the old Snapshot's reconcile time to land.
///
/// Then the receiver must have logged the marker EXACTLY ONCE (the new run's),
/// and the old Snapshot must never gain `postCompletedAt`. Before the fix, the
/// old Snapshot fired the hook too — two marker requests, and a stamp.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn hooks_added_later_never_fire_for_a_finished_snapshot() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem, Need::HttpEcho])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    let src = "e2e-hooks-src-arming";
    ensure_hooks_world(&client, src).await;

    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policy = "e2e-hooks-arming-cfg";
    let marker = "kopiur-e2e-arming-829";

    // 1. A hook-less policy and a finished run of it.
    let cfg = snapshot_policy_json(
        E2E_NAMESPACE,
        policy,
        "Repository",
        REPO,
        serde_json::json!({ "sources": [ { "pvc": { "name": src } } ] }),
    );
    let _ = configs.create(&PostParams::default(), &cr(cfg)).await;
    let old = "e2e-hooks-arming-old";
    create_snapshot(&backups, old, policy).await;
    wait_phase(&backups, old, "Succeeded")
        .await
        .expect("the hook-less run should succeed");
    let old_status = status_json(&backups, old).await;
    assert_eq!(
        old_status
            .pointer("/hooks/postPlan")
            .and_then(|v| v.as_str()),
        Some("NotArmed"),
        "a run launched without afterSnapshot hooks must pin NotArmed: {old_status}"
    );

    // 2. The policy gains an afterSnapshot hook.
    let hooks = serde_json::json!({ "spec": { "hooks": { "afterSnapshot": [ { "httpRequest": {
        "url": consts::HTTP_ECHO_URL,
        "method": "POST",
        "body": "{\"event\":\"resume\"}",
        "headers": [ { "name": "X-Kopiur-E2e", "value": marker } ],
        "timeout": "30s"
    } } ] } } });
    configs
        .patch(policy, &PatchParams::default(), &Patch::Merge(&hooks))
        .await
        .expect("add afterSnapshot hooks to the policy");

    // 3. Force the old Snapshot through a fresh reconcile.
    let nudge = serde_json::json!({ "metadata": { "annotations": {
        "e2e.kopiur.home-operations.com/nudge-829": "1"
    } } });
    backups
        .patch(old, &PatchParams::default(), &Patch::Merge(&nudge))
        .await
        .expect("nudge the finished Snapshot");

    // 4. Positive control: a run launched WITH the hook fires it exactly once.
    let new = "e2e-hooks-arming-new";
    create_snapshot(&backups, new, policy).await;
    wait_phase(&backups, new, "Succeeded")
        .await
        .expect("the hooked run should succeed");
    let new_status = wait_post_stamp(&backups, new).await;
    assert_eq!(
        new_status
            .pointer("/hooks/postPlan")
            .and_then(|v| v.as_str()),
        Some("Armed"),
        "{new_status}"
    );

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "the receiver logged the new run's hook",
        default_timeout(),
        poll_interval(),
        || {
            let pods = pods.clone();
            async move { Ok((marker_count(&pods, marker).await >= 1).then_some(())) }
        },
    )
    .await
    .expect("the hooked run's afterSnapshot request must reach the receiver");

    // Settle window: the old Snapshot has long since been reconciled (the nudge
    // preceded a whole backup run); give any stray post-hook a further chance to
    // land, and assert it never does.
    for _ in 0..6 {
        let s = status_json(&backups, old).await;
        assert!(
            s.pointer("/hooks/postCompletedAt").is_none(),
            "#829 regression: the finished Snapshot ran hooks the policy gained later: {s}"
        );
        tokio::time::sleep(poll_interval()).await;
    }
    assert_eq!(
        marker_count(&pods, marker).await,
        1,
        "#829 regression: the afterSnapshot hook fired for a Snapshot that finished before \
         the policy had it"
    );
}

async fn create_snapshot(backups: &Api<Snapshot>, name: &str, policy: &str) {
    let _ = backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                name,
                policy,
                serde_json::json!({}),
            )),
        )
        .await;
}

/// The post-hook stamp lands in the controller's follow-up reconcile, a beat
/// after the mover's terminal `Succeeded` — poll for it (see `http_hooks.rs`).
async fn wait_post_stamp(backups: &Api<Snapshot>, name: &str) -> serde_json::Value {
    wait_until(
        "snapshot stamps hooks.postCompletedAt",
        default_timeout(),
        poll_interval(),
        || {
            let backups = backups.clone();
            async move {
                let s = status_json(&backups, name).await;
                Ok(s.pointer("/hooks/postCompletedAt")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| !t.is_empty())
                    .then_some(s))
            }
        },
    )
    .await
    .expect("status.hooks.postCompletedAt must be stamped on the hooked run")
}

/// How many requests carrying `marker` the echo receiver has logged (it logs
/// each request's headers once; header names arrive lowercased).
async fn marker_count(pods: &Api<Pod>, marker: &str) -> usize {
    let Ok(list) = pods
        .list(&ListParams::default().labels("app=http-echo"))
        .await
    else {
        return 0;
    };
    let mut total = 0;
    for pod in list.items {
        let Some(name) = pod.metadata.name else {
            continue;
        };
        let logs = pods
            .logs(&name, &LogParams::default())
            .await
            .unwrap_or_default();
        total += logs.matches(marker).count();
    }
    total
}
