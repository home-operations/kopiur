//! Producer failures: a failing producer, and zero or two matching pods.

use super::*;
const FAIL_SUBPATH: &str = "stream-fail";
const FAIL_REPO: &str = "e2e-stream-fail-repo";

/// Acceptance 2 — THE correctness criterion. The producer emits real bytes and then
/// fails; the Snapshot must fail AND leave no usable snapshot behind.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn failing_producer_leaves_no_usable_snapshot() {
    let Some(world) = World::connect().await else {
        eprintln!("no cluster; skipping");
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_repo(&client, FAIL_SUBPATH).await;
    annotate_namespace(&client, E2E_NAMESPACE, true).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                FAIL_REPO,
                FAIL_SUBPATH,
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&repos, FAIL_REPO, "Ready")
        .await
        .expect("repo Ready");

    ensure_producer(&client, "stream-fail-db").await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = policies
        .create(
            &PostParams::default(),
            &cr(stream_policy_json(
                "stream-fail-policy",
                FAIL_REPO,
                "stream-fail-db",
                // Bytes first, THEN failure: the shape that would otherwise be
                // stored as a complete-looking but truncated dump.
                serde_json::json!(["sh", "-c", "printf 'partial data\\n'; exit 7"]),
                "dump.sql",
            )),
        )
        .await;

    let snaps: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = snaps
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "stream-fail-snap",
                "stream-fail-policy",
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&snaps, "stream-fail-snap", "Failed")
        .await
        .expect("a failing producer must fail the Snapshot");

    // And no snapshot may exist in the repository for that identity: a Restore that
    // asks for the latest must find nothing rather than a truncated dump.
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let probe = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "stream-fail-probe", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": FAIL_REPO },
            "source": { "identity": {
                "username": "stream-fail-policy",
                "hostname": "e2e",
                "sourcePath": "/stream/dump.sql"
            }},
            "target": { "pvc": { "name": "stream-fail-dst", "capacity": "1Gi" } },
            "policy": { "onMissingSnapshot": "Fail", "waitTimeout": "60s" }
        }
    });
    let _ = restores.create(&PostParams::default(), &cr(probe)).await;
    wait_phase(&restores, "stream-fail-probe", "Failed")
        .await
        .expect(
            "restoring the aborted identity must FAIL (nothing was stored); if this \
             completes, a truncated dump was retained as a usable backup",
        );
}

/// Acceptance 3 — selector mismatches fail clearly, and say what to do.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn zero_pod_matches_fails_with_an_actionable_message() {
    let Some(world) = World::connect().await else {
        eprintln!("no cluster; skipping");
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_repo(&client, SUBPATH).await;
    annotate_namespace(&client, E2E_NAMESPACE, true).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(
            &PostParams::default(),
            &cr(repository_json(REPO, SUBPATH, serde_json::json!({}))),
        )
        .await;
    wait_phase(&repos, REPO, "Ready").await.expect("repo Ready");

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = policies
        .create(
            &PostParams::default(),
            &cr(stream_policy_json(
                "stream-nopod-policy",
                REPO,
                "no-such-workload",
                serde_json::json!(["sh", "-c", "echo hi"]),
                "dump.sql",
            )),
        )
        .await;

    let snaps: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = snaps
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "stream-nopod-snap",
                "stream-nopod-policy",
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&snaps, "stream-nopod-snap", "Failed")
        .await
        .expect("a selector matching no pod must fail the Snapshot");

    let got = snaps.get("stream-nopod-snap").await.expect("snapshot");
    let text = serde_json::to_string(&got.status).unwrap_or_default();
    assert!(
        text.contains("no pod matches podSelector"),
        "the failure must name the selector problem, got: {text}"
    );
}

/// Acceptance 3b — TWO Running matches is a named refusal, never an arbitrary pick.
///
/// The one the unit tests cannot prove. `pick_stream_pod` is pure and already
/// covered off-cluster, but the thing that matters operationally is that a real
/// two-replica workload reaches that function at all — i.e. that the mover LISTS
/// by the rendered selector rather than taking the first pod the controller
/// happened to resolve at plan time. A backup that silently dumped whichever
/// replica was scheduled first would look completely healthy: green Snapshot,
/// plausible byte count, and contents that depend on scheduling. So this asserts
/// the Snapshot FAILS and that the message names the count and the pods.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn two_running_pod_matches_fails_naming_the_candidates() {
    let Some(world) = World::connect().await else {
        eprintln!("no cluster; skipping");
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_repo(&client, SUBPATH).await;
    annotate_namespace(&client, E2E_NAMESPACE, true).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(
            &PostParams::default(),
            &cr(repository_json(REPO, SUBPATH, serde_json::json!({}))),
        )
        .await;
    wait_phase(&repos, REPO, "Ready").await.expect("repo Ready");

    // Two pods, ONE label. A dedicated label so no other scenario's selector can
    // see them, and both are torn down before returning (the binary is
    // --test-threads=1, so a leftover would break every later scenario).
    const APP: &str = "stream-replicas";
    ensure_producer_labeled(&client, "stream-replica-a", APP).await;
    ensure_producer_labeled(&client, "stream-replica-b", APP).await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = policies
        .create(
            &PostParams::default(),
            &cr(stream_policy_json(
                "stream-twopod-policy",
                REPO,
                APP,
                serde_json::json!(["sh", "-c", "echo hi"]),
                "dump.sql",
            )),
        )
        .await;

    let snaps: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = snaps
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "stream-twopod-snap",
                "stream-twopod-policy",
                serde_json::json!({}),
            )),
        )
        .await;
    let verdict = wait_phase(&snaps, "stream-twopod-snap", "Failed").await;

    let got = snaps.get("stream-twopod-snap").await.expect("snapshot");
    let text = serde_json::to_string(&got.status).unwrap_or_default();

    // Tear down before asserting, so a failed assertion cannot poison the rest of
    // the run with two same-labelled pods still standing.
    drop_producer(&client, "stream-replica-a").await;
    drop_producer(&client, "stream-replica-b").await;

    verdict.expect("two Running matches must FAIL the Snapshot, never pick one");
    assert!(
        text.contains("matched 2 running pods"),
        "the failure must name the count, got: {text}"
    );
    assert!(
        text.contains("stream-replica-a") && text.contains("stream-replica-b"),
        "the failure must name the candidate pods so an admin can narrow the \
         selector, got: {text}"
    );
    // And nothing was written: an arbitrary pick would have produced a snapshot.
    assert!(
        got.status
            .as_ref()
            .and_then(|s| s.snapshot.as_ref())
            .is_none(),
        "a refused multi-match must leave no kopia snapshot recorded: {text}"
    );
}
