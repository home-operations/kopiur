//! One policy over a repository on direct storage and one behind the server.

use super::*;

/// The directly connected repository's directory on the node, in `REPO_SUBPATHS` and the
/// node-seed task. Shared by the scenarios, whose policies have different names.
pub const DIRECT_SUBPATH: &str = "kserver";

/// This run's `Repository` on direct storage, `Ready`.
pub async fn ready_direct_repository(scene: &Scene) -> String {
    let name = scene.name("direct");
    ensure_repo(&scene.client(), DIRECT_SUBPATH).await;
    scene
        .create::<Repository>(repository_json(&name, DIRECT_SUBPATH, json!({})))
        .await;
    scene.repository_phase(&name, "Ready").await;
    name
}

/// A policy that writes the source to every one of `repositories`.
pub async fn fan_out_policy(scene: &Scene, name: &str, repositories: &[&str]) {
    let source = json!({ "sources": [{ "pvc": { "name": SOURCE_PVC } }] });
    scene
        .create::<SnapshotPolicy>(multi_repo_policy_json(
            E2E_NAMESPACE,
            name,
            repositories,
            source,
        ))
        .await;
}

/// A GitOps tool applies in any order. Here the backups come first, then the policy, the
/// repositories, and at the very end the login Secret. All of it settles by itself, and
/// each repository records the policy its own way.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn fan_out_over_direct_and_server_applied_in_the_wrong_order() {
    let Some(scene) = Scene::new("fan").await else {
        return;
    };
    let login = KopiaLogin::OwnIdentity;
    let (direct, served) = (scene.name("direct"), scene.name("served"));
    let policy = scene.name("policy");
    let backups = [
        (scene.name("to-direct"), &direct),
        (scene.name("to-served"), &served),
    ];
    for (backup, repo) in &backups {
        let pin = json!({ "repository": { "kind": "Repository", "name": repo } });
        scene.start_backup(backup, &policy, pin).await;
    }
    fan_out_policy(&scene, &policy, &[&direct, &served]).await;
    let secret = scene.name("login");
    let mut backend = backend(scene.server(), login, "Login");
    backend["kopiaServer"]["login"]["passwordSecretRef"]["name"] = secret.as_str().into();
    scene
        .create::<Repository>(server_repository(&served, backend, json!({})))
        .await;
    assert_eq!(ready_direct_repository(&scene).await, direct);
    let password = login.password();
    let entries = [(consts::KEY_KOPIA_PASSWORD, password.as_str())];
    kopiur_e2e::apply_secret(&scene.client(), E2E_NAMESPACE, &secret, &entries)
        .await
        .expect("the login Secret");

    scene.repository_phase(&served, "Ready").await;
    let mut ids = Vec::new();
    for (backup, _) in &backups {
        ids.push(scene.backed_up(backup).await);
    }
    let [direct_id, served_id] = &ids[..] else {
        unreachable!("two backups")
    };
    let stored = scene.on_server(&login_identity(login, &policy)).await;
    assert_eq!(stored, std::slice::from_ref(served_id));
    assert!(!stored.contains(direct_id), "each repository has its own");

    // What the policy shows for each repository, and data from both.
    let status = status_json(&scene.api::<SnapshotPolicy>(), &policy).await;
    assert_eq!(
        status["resolved"]["repositories"].as_array().map(Vec::len),
        Some(2)
    );
    for ((backup, repo), what) in backups.iter().zip(["r-direct", "r-served"]) {
        let restore = scene.name(what);
        let source = json!({ "snapshotRef": { "name": backup } });
        scene.restore(&restore, repo, source, "Completed").await;
        scene.assert_same_data(&restore).await;
    }
}
