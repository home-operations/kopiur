//! Backup, restore and delete, once per `snapshotIdentity`.

use super::*;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;

/// Somebody else's snapshot on the same server.
const NEIGHBOUR: &str = "alice@laptop:/home/alice";

/// With both rules, every policy keeps its own `username@hostname`. The certificate is
/// trusted through its CA here, which kopia needs on every single command.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn per_policy_round_trip() {
    let Some(scene) = Scene::new("pp").await else {
        return;
    };
    let login = KopiaLogin::PerPolicy;
    let backend = trusting_the_ca(backend(scene.server(), login, "PerPolicy"));
    let neighbour = scene
        .server()
        .snapshot_as(NEIGHBOUR)
        .await
        .expect("a neighbour's snapshot");

    let repository = round_trip(&scene, backend, policy_identity).await;

    // This login may see and delete everything, so what keeps Kopiur off other people's
    // snapshots is Kopiur: they show up, and nothing adopts or removes them.
    let uid = repository.uid().expect("uid");
    let row = wait_until(
        "the neighbour's snapshot shows up as discovered",
        default_timeout(),
        poll_interval(),
        || async {
            let rows = discovered_rows(&scene.client(), E2E_NAMESPACE, &uid)
                .await
                .unwrap_or_default();
            Ok(rows.into_iter().find(|r| snapshot_kopia_id(r) == neighbour))
        },
    )
    .await
    .expect("discovered row");
    assert_eq!(row_identity(&row), NEIGHBOUR);
    assert!(scene.on_server(NEIGHBOUR).await.contains(&neighbour));
}

/// Without any rule, everything goes under the login's own name, and the login neither
/// sees nor touches anybody else's snapshots.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn login_round_trip() {
    let Some(scene) = Scene::new("lg").await else {
        return;
    };
    let login = KopiaLogin::OwnIdentity;
    let backend = backend(scene.server(), login, "Login");
    let neighbour = scene
        .server()
        .snapshot_as(NEIGHBOUR)
        .await
        .expect("a neighbour's snapshot");

    let recorded = |policy: &str| login_identity(login, policy);
    let repository = round_trip(&scene, backend, recorded).await;

    let uid = repository.uid().expect("uid");
    let rows = discovered_rows(&scene.client(), E2E_NAMESPACE, &uid)
        .await
        .expect("list discovered Snapshots");
    let strangers: Vec<String> = rows.iter().map(row_identity).collect();
    assert!(
        !strangers.iter().any(|i| i == NEIGHBOUR),
        "the login must not see {NEIGHBOUR}: {strangers:?}"
    );
    assert!(scene.on_server(NEIGHBOUR).await.contains(&neighbour));
}

/// `recorded` gives the name a policy's snapshots must have on the server.
async fn round_trip(
    scene: &Scene,
    backend: Value,
    recorded: impl Fn(&str) -> String,
) -> Repository {
    let (repo, policy) = (scene.name("repo"), scene.name("policy"));
    let before = repository_id(scene.server()).await;
    let repository = scene.ready_repository(&repo, backend, json!({})).await;
    assert_leaves_the_repository_to_its_server(scene, &repo).await;

    scene.policy(&policy, &repo, json!({})).await;
    let (first, second) = (scene.name("one"), scene.name("two"));
    let first_id = scene.backup(&first, &policy).await;
    let second_id = scene.backup(&second, &policy).await;
    let identity = recorded(&policy);
    assert_recorded_only_as(scene, &identity, &policy, [&first_id, &second_id]).await;

    // By object, and by policy, which has to find the recorded name by itself.
    let by_ref = json!({ "snapshotRef": { "name": first } });
    assert_restores(scene, "by-ref", &repo, by_ref, &first_id).await;
    let by_policy = json!({ "fromPolicy": { "name": policy } });
    assert_restores(scene, "by-policy", &repo, by_policy, &second_id).await;

    // One goes and the other stays. Then the last one of the identity goes, after which
    // the server's listing says nothing about it any more.
    scene.delete_snapshot(&first).await;
    scene.wait_gone(&first).await;
    assert_eq!(scene.on_server(&identity).await, [second_id]);
    scene.delete_snapshot(&second).await;
    scene.wait_gone(&second).await;
    assert!(scene.on_server(&identity).await.is_empty());
    assert_delete_runs_are_reaped(scene).await;

    assert_eq!(
        repository_id(scene.server()).await,
        before,
        "the server still has the repository it started with"
    );
    repository
}

/// `made` are the snapshots under `identity`, and none of `policy` is anywhere else.
async fn assert_recorded_only_as(scene: &Scene, identity: &str, policy: &str, made: [&str; 2]) {
    let mut stored = scene.on_server(identity).await;
    stored.sort();
    let mut made = made.map(str::to_string);
    made.sort();
    assert_eq!(stored, made, "both are recorded as {identity}");
    let all = scene.server().snapshots().await.expect("list");
    let elsewhere: Vec<_> = all
        .iter()
        .filter(|s| s.identity.contains(policy) && s.identity != identity)
        .collect();
    assert!(
        elsewhere.is_empty(),
        "recorded under a second name: {elsewhere:?}"
    );
}

/// A restore from `source` picks the kopia snapshot `id` and brings back the same data.
async fn assert_restores(scene: &Scene, what: &str, repo: &str, source: Value, id: &str) {
    let name = scene.name(what);
    let status = scene.restore(&name, repo, source, "Completed").await;
    assert_eq!(
        status["resolved"]["kopiaSnapshotID"], id,
        "{what}: {status}"
    );
    scene.assert_same_data(&name).await;
}

/// Nothing is maintained, created or configured, and the pin names the server.
async fn assert_leaves_the_repository_to_its_server(scene: &Scene, repo: &str) {
    let message = scene
        .message_of::<Repository>(repo, "MaintenanceConfigured", "ManagedByServer")
        .await;
    assert!(!message.is_empty());
    let status = status_json(&scene.api::<Repository>(), repo).await;
    assert_eq!(status["uniqueId"], pin(consts::KOPIA_SERVER_URL).as_str());

    let maintenances: Api<Maintenance> = Api::all(scene.client());
    let list = maintenances.list(&ListParams::default()).await;
    let ours: Vec<String> = list
        .expect("list Maintenances")
        .iter()
        .filter(|m| m.spec.repository.name == repo)
        .map(ResourceExt::name_any)
        .collect();
    assert!(ours.is_empty(), "no Maintenance may exist: {ours:?}");
}

/// The ID of the repository the server holds, which a re-created one would change.
async fn repository_id(server: &KopiaServer) -> String {
    let out = server
        .kopia(&["repository", "status", "--json"])
        .await
        .expect("repository status");
    let status: Value = serde_json::from_str(&out).expect("JSON");
    let id = status["uniqueIDHex"].as_str().map(str::to_string);
    id.unwrap_or_else(|| panic!("no uniqueIDHex in {status}"))
}

/// The delete Jobs and the `ConfigMap`s with their results do not stay behind.
async fn assert_delete_runs_are_reaped(scene: &Scene) {
    let (jobs, results): (Api<Job>, Api<ConfigMap>) = (scene.api(), scene.api());
    wait_until(
        "delete Jobs and their results are reaped",
        default_timeout(),
        poll_interval(),
        || async {
            let all = ListParams::default();
            let jobs = jobs.list(&all).await?;
            let results = results.list(&all).await?;
            let names = jobs.iter().map(ResourceExt::name_any);
            let left: Vec<String> = names
                .chain(results.iter().map(ResourceExt::name_any))
                .filter(|n| n.starts_with("snapdel-"))
                .collect();
            Ok(left.is_empty().then_some(()))
        },
    )
    .await
    .expect("no snapdel-* object is left");
}
