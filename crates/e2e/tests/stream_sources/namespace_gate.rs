//! Stream sources are gated until the namespace opts in.

use super::*;

/// The namespace opt-in actually gates: without the annotation the run parks
/// instead of exec'ing. Uses its own policy so it cannot race the others.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn gate_blocks_until_namespace_opts_in() {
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

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(
            &PostParams::default(),
            &cr(repository_json(REPO, SUBPATH, serde_json::json!({}))),
        )
        .await;
    wait_phase(&repos, REPO, "Ready").await.expect("repo Ready");
    ensure_producer(&client, "stream-gate-db").await;

    // Opt OUT first, so the gate is the thing being observed.
    annotate_namespace(&client, E2E_NAMESPACE, false).await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = policies
        .create(
            &PostParams::default(),
            &cr(stream_policy_json(
                "stream-gate-policy",
                REPO,
                "stream-gate-db",
                serde_json::json!(["sh", "-c", "echo gated"]),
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
                "stream-gate-snap",
                "stream-gate-policy",
                serde_json::json!({}),
            )),
        )
        .await;

    // It must PARK with the actionable condition, not run and not fail outright.
    wait_until(
        "stream-gate-snap parked at StreamExecNotPermitted",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(snaps
                .get_opt("stream-gate-snap")
                .await?
                .map(|s| serde_json::to_string(&s.status).unwrap_or_default())
                .filter(|t| t.contains("StreamExecNotPermitted"))
                .map(|_| ()))
        },
    )
    .await
    .expect("a stream Snapshot must park at StreamExecNotPermitted without the opt-in");

    // Opting in releases it.
    annotate_namespace(&client, E2E_NAMESPACE, true).await;
    wait_phase(&snaps, "stream-gate-snap", "Succeeded")
        .await
        .expect("annotating the namespace should release the parked Snapshot");

    // Leave the shard's other scenarios their fixtures.
    let _ = snaps
        .delete("stream-gate-snap", &DeleteParams::default())
        .await;
}
