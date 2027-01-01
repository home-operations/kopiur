//! `mode: ReadOnly`. A kopia server carries out writes even for a client that connected
//! read-only, so nothing but Kopiur keeps this promise.

use super::*;
use kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION;

/// A login that may do everything, on a repository that is switched to read-only after a
/// backup: no backup, no pin and no delete reaches the server, and a restore still works.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn read_only_writes_nothing() {
    let Some(scene) = Scene::new("ro").await else {
        return;
    };
    let (repo, policy) = (scene.name("repo"), scene.name("policy"));
    let backend = backend(scene.server(), KopiaLogin::PerPolicy, "PerPolicy");
    scene.ready_repository(&repo, backend, json!({})).await;
    scene.policy(&policy, &repo, json!({})).await;
    let backup = scene.name("backup");
    scene.backup(&backup, &policy).await;

    set_mode(&scene, &repo, "ReadOnly").await;
    let before = everything(scene.server()).await;

    let refused = scene.name("refused");
    scene.start_backup(&refused, &policy, json!({})).await;
    scene
        .message_of::<Snapshot>(&refused, "RepositoryWritable", "RepositoryReadOnly")
        .await;
    scene.snapshot_phase(&refused, "Failed").await;
    scene
        .merge::<Snapshot>(&backup, json!({ "spec": { "pin": true } }))
        .await
        .expect("ask for a pin");
    let message = scene
        .message_of::<Snapshot>(&backup, "Pinned", "RepositoryReadOnly")
        .await;
    assert_says(&message, &["ReadWrite"]);
    let restore = scene.name("restore");
    let source = json!({ "snapshotRef": { "name": backup } });
    scene.restore(&restore, &repo, source, "Completed").await;
    scene.assert_same_data(&restore).await;
    scene.delete_snapshot(&backup).await;
    let message = scene
        .message_of::<Snapshot>(
            &backup,
            KOPIA_SNAPSHOT_DELETED_CONDITION,
            "RepositoryReadOnly",
        )
        .await;
    assert_says(&message, &["ReadWrite"]);
    assert_eq!(everything(scene.server()).await, before);

    // Allowed again, the deletion that was asked for goes through.
    set_mode(&scene, &repo, "ReadWrite").await;
    scene.wait_gone(&backup).await;
    let left = scene.on_server(&policy_identity(&policy)).await;
    assert!(left.is_empty(), "{left:?}");
}

/// Change the mode and wait until the reconciler has seen it.
async fn set_mode(scene: &Scene, repo: &str, mode: &str) {
    let patched: Repository = scene
        .merge(repo, json!({ "spec": { "mode": mode } }))
        .await
        .expect("change the mode");
    let generation = patched.metadata.generation;
    let api: Api<Repository> = scene.api();
    wait_until(
        &format!("{repo} is Ready as {mode}"),
        default_timeout(),
        poll_interval(),
        || async {
            let status = status_json(&api, repo).await;
            let seen = status["observedGeneration"].as_i64() == generation;
            Ok((seen && status["phase"] == "Ready").then_some(()))
        },
    )
    .await
    .expect("the mode is seen");
}

/// The server's snapshots with their pins, and all policies, as text to compare.
async fn everything(server: &KopiaServer) -> (Value, Value) {
    let read = async |args: &[&str]| -> Value {
        let out = server.kopia(args).await.expect("read on the server");
        serde_json::from_str(&out).expect("JSON")
    };
    (
        read(&["snapshot", "list", "--all", "--json", "--show-identical"]).await,
        read(&["policy", "list", "--json"]).await,
    )
}
