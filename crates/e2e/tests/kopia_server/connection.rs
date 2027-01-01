//! Getting to the server at all: its certificate, the password, and an outage.

use super::*;
use std::time::Instant;

/// On a batch delete Job: the UIDs of the Snapshots it is for, separated by commas.
const DELETE_MEMBERS: &str = "kopiur.home-operations.com/delete-members";

/// A pin for another certificate, then the right one in the form `openssl` prints.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn wrong_fingerprint_is_refused_and_can_be_corrected() {
    let Some(scene) = Scene::new("fp").await else {
        return;
    };
    let server = scene.server();
    let repo = scene.name("repo");
    let mut backend = backend(server, KopiaLogin::OwnIdentity, "Login");
    backend["kopiaServer"]["trust"]["fingerprint"]["sha256"] = "ab".repeat(32).into();
    scene
        .create::<Repository>(server_repository(&repo, backend, json!({})))
        .await;
    let status = failed_status(&scene, &repo, "ServerCertificateUntrusted").await;
    let message = condition_field(&status, "Ready", "message").unwrap_or_default();
    assert_says(&message, &["update the fingerprint", "Fix:"]);
    assert!(status["uniqueId"].is_null(), "nothing is pinned: {status}");

    let digits: Vec<char> = server.fingerprint().to_uppercase().chars().collect();
    let pairs: Vec<String> = digits.chunks(2).map(|c| c.iter().collect()).collect();
    let fix = json!({ "spec": { "backend": { "kopiaServer": {
        "trust": { "fingerprint": { "sha256": pairs.join(":") } } } } } });
    scene
        .merge::<Repository>(&repo, fix)
        .await
        .expect("correct the fingerprint");
    scene.repository_phase(&repo, "Ready").await;
}

/// The Secret has the wrong password, is corrected, and later follows a rotation that the
/// server made first. The Repository itself is never edited. While the login is refused, a
/// deletion waits and says so instead of starting Jobs that cannot work.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn corrected_and_rotated_passwords_need_no_other_edit() {
    let Some(scene) = Scene::new("pw").await else {
        return;
    };
    let (server, login) = (scene.server(), KopiaLogin::OwnIdentity);
    let (repo, policy) = (scene.name("repo"), scene.name("policy"));
    let put = async |password: &str| {
        let put = server.put_login_secret(login, password).await;
        put.expect("write the login Secret");
    };

    put("not-the-password").await;
    let probe = json!({ "health": { "probe": { "interval": "30s", "failureThreshold": 3 } } });
    let object = server_repository(&repo, backend(server, login, "Login"), probe);
    scene.create::<Repository>(object).await;
    let status = failed_status(&scene, &repo, "ServerAccessDenied").await;
    let message = condition_field(&status, "Ready", "message").unwrap_or_default();
    assert_says(&message, &["the password is wrong", "Fix:"]);
    let corrected = Instant::now();
    put(&login.password()).await;
    let ready = scene.repository_phase(&repo, "Ready").await;
    eprintln!("Ready {:?} after the correction", corrected.elapsed());
    scene.policy(&policy, &repo, json!({})).await;
    let before = scene.name("before");
    scene.backup(&before, &policy).await;

    let used = |r: &Repository| status_of(r)["resolvedCredentialVersion"].clone();
    let old = used(&ready);
    assert!(old.is_string(), "{:#}", status_of(&ready));
    server
        .change_password(login, "rotated-password")
        .await
        .expect("rotate on the server");
    // One refusal is enough, whatever the threshold says about outages.
    scene.repository_phase(&repo, "Degraded").await;
    assert_deletion_waits_for_the_login(&scene, &before).await;
    put("rotated-password").await;
    let rotated = Instant::now();
    let api: Api<Repository> = scene.api();
    wait_until(
        "the repository reconnects with the rotated password",
        default_timeout(),
        poll_interval(),
        || async {
            let now = api.get(&repo).await?;
            let ready = status_of(&now)["phase"] == "Ready";
            Ok((ready && used(&now) != old).then_some(()))
        },
    )
    .await
    .expect("reconnected");
    eprintln!("Ready {:?} after the rotation", rotated.elapsed());
    scene.wait_gone(&before).await;
    let id = scene.backup(&scene.name("after"), &policy).await;
    let stored = scene.on_server(&login_identity(login, &policy)).await;
    assert_eq!(stored, [id], "the deleted one is gone from the server too");
    // The next scenario's `ensure` resets both passwords.
}

/// The server goes away under a policy that also writes to direct storage. That half goes
/// on; the other waits, and finishes once the server is back, without anybody's help.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn an_outage_degrades_and_recovers_by_itself() {
    let Some(scene) = Scene::new("out").await else {
        return;
    };
    let (server, login) = (scene.server(), KopiaLogin::OwnIdentity);
    let probe = json!({ "health": { "probe": { "interval": "30s", "failureThreshold": 1 } } });
    let served = scene.name("served");
    let backend = backend(server, login, "Login");
    scene.ready_repository(&served, backend, probe).await;
    let direct = fan_out::ready_direct_repository(&scene).await;
    let policy = scene.name("policy");
    fan_out::fan_out_policy(&scene, &policy, &[&direct, &served]).await;

    server.stop().await.expect("stop the server");
    scene.repository_phase(&served, "Degraded").await;
    let message = scene
        .message_of::<Repository>(&served, "Ready", "BackendUnreachable")
        .await;
    assert_says(&message, &["unreachable"]);
    let [on_direct, on_served] = [scene.name("to-direct"), scene.name("to-served")];
    for (backup, repo) in [(&on_direct, &direct), (&on_served, &served)] {
        let pin = json!({ "repository": { "kind": "Repository", "name": repo } });
        scene.start_backup(backup, &policy, pin).await;
    }
    scene.backed_up(&on_direct).await;
    let waiting = scene
        .message_of::<Snapshot>(&on_served, "Ready", "RepositoryNotReady")
        .await;
    assert_says(&waiting, &[&served]);

    server.start().await.expect("start the server");
    let back = scene.repository_phase(&served, "Ready").await;
    let status = status_of(&back);
    assert_eq!(status["uniqueId"], pin(consts::KOPIA_SERVER_URL).as_str());
    let id = scene.backed_up(&on_served).await;
    assert_eq!(scene.on_server(&login_identity(login, &policy)).await, [id]);
}

/// Delete `backup` while the server refuses the login: it says why and how to go on, and
/// no delete Job is started.
async fn assert_deletion_waits_for_the_login(scene: &Scene, backup: &str) {
    let snapshot: Snapshot = scene.api().get(backup).await.expect("read the Snapshot");
    let uid = snapshot.uid().expect("uid");
    scene.delete_snapshot(backup).await;
    let condition = kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION;
    let message = scene
        .message_of::<Snapshot>(backup, condition, "RepositoryRefusedByServer")
        .await;
    let hatch = "kopiur.home-operations.com/skip-snapshot-cleanup";
    assert_says(&message, &["password", hatch]);
    let jobs: Api<k8s_openapi::api::batch::v1::Job> = scene.api();
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        let all = jobs.list(&ListParams::default()).await.expect("list Jobs");
        let covers = |j: &&k8s_openapi::api::batch::v1::Job| {
            let members = j.annotations().get(DELETE_MEMBERS);
            members.is_some_and(|m| m.split(',').any(|member| member == uid))
        };
        let deletes: Vec<String> = all
            .iter()
            .filter(covers)
            .map(ResourceExt::name_any)
            .collect();
        assert!(deletes.is_empty(), "started in vain: {deletes:?}");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Wait for a `Failed` repository whose `Ready` condition has `reason`.
async fn failed_status(scene: &Scene, repo: &str, reason: &str) -> Value {
    scene.repository_phase(repo, "Failed").await;
    scene.message_of::<Repository>(repo, "Ready", reason).await;
    status_json(&scene.api::<Repository>(), repo).await
}

/// The very first connect finds nobody listening. That is `Failed` and stays so although
/// the server comes up, until somebody asks for another try the documented way.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn a_first_connect_to_a_silent_server_waits_to_be_asked_again() {
    let Some(scene) = Scene::new("late").await else {
        return;
    };
    let repo = scene.name("repo");
    let address = SilentAddress::create(&scene).await;
    let mut backend = backend(scene.server(), KopiaLogin::OwnIdentity, "Login");
    backend["kopiaServer"]["url"] = address.url().into();
    scene
        .create::<Repository>(server_repository(&repo, backend, json!({})))
        .await;
    failed_status(&scene, &repo, "RepositoryUnavailable").await;

    address.answer(&scene).await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    let status = status_json(&scene.api::<Repository>(), &repo).await;
    assert_eq!(status["phase"], "Failed", "{status:#}");
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let again = json!({ "metadata": { "annotations": {
        "kopiur.home-operations.com/reverify-requested-at": now } } });
    scene
        .merge::<Repository>(&repo, again)
        .await
        .expect("ask for another try");
    scene.repository_phase(&repo, "Ready").await;
}

/// `passwordSecretRef.namespace` names another namespace, and the repository's own has a
/// Secret of the same name. A Job can only read the one next to it, so that one counts,
/// and the other, which holds a wrong password here, is never sent. Comparing the two
/// would look like a password that keeps changing: a new Job after every Job.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn a_password_in_another_namespace_connects_once() {
    let Some(scene) = Scene::new("ns").await else {
        return;
    };
    let (client, login) = (scene.client(), KopiaLogin::OwnIdentity);
    let (repo, secret) = (scene.name("repo"), scene.name("login"));
    let elsewhere = scene.name("elsewhere");
    kopiur_e2e::ensure_namespace(&client, &elsewhere)
        .await
        .expect("the other namespace");
    let password = login.password();
    for (namespace, value) in [
        (elsewhere.as_str(), "not-the-password"),
        (E2E_NAMESPACE, password.as_str()),
    ] {
        let entries = [(consts::KEY_KOPIA_PASSWORD, value)];
        kopiur_e2e::apply_secret(&client, namespace, &secret, &entries)
            .await
            .expect("a login Secret");
    }
    let mut backend = backend(scene.server(), login, "Login");
    backend["kopiaServer"]["login"]["passwordSecretRef"] =
        json!({ "name": secret, "namespace": elsewhere });
    scene.ready_repository(&repo, backend, json!({})).await;

    // The probe is due every 30 minutes, so nothing has a reason to connect again.
    let mut seen = std::collections::BTreeSet::new();
    let until = Instant::now() + Duration::from_secs(90);
    while Instant::now() < until {
        seen.extend(connect_jobs(&scene, &repo).await);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(seen.len() <= 1, "connected again and again: {seen:?}");
    scene.repository_phase(&repo, "Ready").await;
    let namespaces: Api<k8s_openapi::api::core::v1::Namespace> = Api::all(client);
    let _ = namespaces
        .delete(&elsewhere, &DeleteParams::default())
        .await;
}

/// The UIDs of the Jobs that exist now and connect to `repo`.
async fn connect_jobs(scene: &Scene, repo: &str) -> Vec<String> {
    let jobs: Api<k8s_openapi::api::batch::v1::Job> = scene.api();
    let list = jobs.list(&ListParams::default()).await;
    let all = list.map(|l| l.items).unwrap_or_default();
    all.iter()
        .filter(|j| j.name_any().starts_with(repo))
        .filter_map(ResourceExt::uid)
        .collect()
}
