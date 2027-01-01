//! `PerPolicy` with a login that lacks its access rules, from the start or since later.

use super::*;
use kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION;

const LOGIN: KopiaLogin = KopiaLogin::MissingGrants;

/// The administrator forgot both rules, then adds only one, then the other. kopia itself
/// leaves a snapshot behind for every failed attempt when only the policy rule is
/// missing; Kopiur must not.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn missing_rules_are_named_and_leave_nothing_behind() {
    let Some(scene) = Scene::new("acl").await else {
        return;
    };
    let server = scene.server();
    server.revoke(LOGIN).await.expect("start without rules");
    let (repo, policy) = (scene.name("repo"), scene.name("policy"));
    let backend = backend(server, LOGIN, "PerPolicy");
    // The login itself is fine, so the repository connects.
    scene.ready_repository(&repo, backend, json!({})).await;
    scene.policy(&policy, &repo, json!({})).await;
    let identity = policy_identity(&policy);
    let short = identity.split(':').next().expect("username@hostname");
    let [snapshot_rule, policy_rule] = acl_commands(LOGIN);

    for rules in ["none", "snapshot"] {
        if rules == "snapshot" {
            server.grant(LOGIN, "snapshot").await.expect("half a grant");
        }
        let backup = scene.name(rules);
        scene.start_backup(&backup, &policy, json!({})).await;
        scene.snapshot_phase(&backup, "Failed").await;
        let message = failure_message(&scene, &backup).await;
        assert_says(
            &message,
            &[&LOGIN.user(), short, &snapshot_rule, &policy_rule],
        );
        let left = scene.on_server(&identity).await;
        assert!(left.is_empty(), "rules: {rules}; left behind: {left:?}");
    }

    server.grant(LOGIN, "policy").await.expect("the other rule");
    let id = scene.backup(&scene.name("both"), &policy).await;
    assert_eq!(scene.on_server(&identity).await, [id]);
    server.revoke(LOGIN).await.expect("clean up the rules");
}

/// The rules disappear after a backup. The server then leaves the snapshot out of its
/// listing without saying so: a restore must not turn that into an empty volume, and a
/// deletion must not take it for "already gone".
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn a_hidden_snapshot_is_not_taken_for_a_missing_one() {
    let Some(scene) = Scene::new("hid").await else {
        return;
    };
    let server = scene.server();
    server.revoke(LOGIN).await.expect("known rules");
    for target in ["snapshot", "policy"] {
        server.grant(LOGIN, target).await.expect("grant");
    }
    let (repo, policy) = (scene.name("repo"), scene.name("policy"));
    let backend = backend(server, LOGIN, "PerPolicy");
    scene.ready_repository(&repo, backend, json!({})).await;
    scene.policy(&policy, &repo, json!({})).await;
    let backup = scene.name("backup");
    let id = scene.backup(&backup, &policy).await;
    let identity = policy_identity(&policy);

    server.revoke(LOGIN).await.expect("take the rules away");
    let source = json!({ "fromPolicy": { "name": policy } });
    let status = scene
        .restore(&scene.name("restore"), &repo, source, "Failed")
        .await;
    assert!(status["resolved"]["kopiaSnapshotID"].is_null(), "{status}");
    let why = status["failure"]["message"].as_str().unwrap_or_default();
    assert_says(why, &["no snapshot matched", "the kopia server hides it"]);

    scene.delete_snapshot(&backup).await;
    let message = scene
        .message_of::<Snapshot>(
            &backup,
            KOPIA_SNAPSHOT_DELETED_CONDITION,
            "KopiaServerRefusedDelete",
        )
        .await;
    let [snapshot_rule, policy_rule] = acl_commands(LOGIN);
    let hatch = "kopiur.home-operations.com/skip-snapshot-cleanup";
    assert_says(
        &message,
        &[
            &LOGIN.user(),
            &id,
            &identity,
            &snapshot_rule,
            &policy_rule,
            hatch,
        ],
    );
    let kept: Snapshot = scene.api().get(&backup).await.expect("still there");
    assert!(!kept.finalizers().is_empty(), "the finalizer stays");
    assert_eq!(scene.on_server(&identity).await, [id]);

    for target in ["snapshot", "policy"] {
        server.grant(LOGIN, target).await.expect("grant again");
    }
    clear_conditions_until_gone(&scene, &backup).await;
    assert!(scene.on_server(&identity).await.is_empty());
    server.revoke(LOGIN).await.expect("clean up the rules");
}

/// The message of the failed backup's `Ready` condition, once it is about the login. The
/// mover writes the phase and the controller the condition, a moment later.
async fn failure_message(scene: &Scene, backup: &str) -> String {
    let api: Api<Snapshot> = scene.api();
    let found = wait_until(
        &format!("{backup} says which login was refused"),
        default_timeout(),
        poll_interval(),
        || async {
            let status = status_json(&api, backup).await;
            let message = condition_field(&status, "Ready", "message");
            Ok(message.filter(|m| m.contains(&LOGIN.user())))
        },
    )
    .await;
    match found {
        Ok(message) => message,
        Err(e) => panic!("{e}; status: {:#}", status_json(&api, backup).await),
    }
}

/// Kopiur asks a server that refused a deletion again only after 30 minutes. Clearing the
/// conditions is the documented way not to wait. It can take two times: the finished
/// delete Job still says "refused" and only goes in the first of them.
async fn clear_conditions_until_gone(scene: &Scene, backup: &str) {
    let api: Api<Snapshot> = scene.api();
    let clear = json!({ "status": { "conditions": [] } });
    wait_until(
        &format!("{backup} goes after its conditions were cleared"),
        default_timeout(),
        Duration::from_secs(15),
        || async {
            let status = status_json(&api, backup).await;
            let reason = condition_field(&status, KOPIA_SNAPSHOT_DELETED_CONDITION, "reason");
            if reason.as_deref() == Some("KopiaServerRefusedDelete") {
                let params = PatchParams::default();
                api.patch_status(backup, &params, &Patch::Merge(&clear))
                    .await?;
            }
            Ok(api.get_opt(backup).await?.is_none().then_some(()))
        },
    )
    .await
    .expect("deleted without waiting for the 30 minutes");
}
