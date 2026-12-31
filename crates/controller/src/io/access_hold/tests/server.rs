//! The two ways a kopia server repository is unusable until somebody edits something:
//! its URL changed, or the policy asks for what a server cannot do.

use super::*;

const URL: &str = "https://kopia:51515";

fn server_repository(unique_id: &str, mode: &str) -> Value {
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "billing", "uid": "uid-nas" },
        "spec": { "backend": { "kopiaServer": {
            "url": URL,
            "login": { "username": "kopiur", "hostname": "cluster-a",
                       "passwordSecretRef": { "name": "login" } },
            "snapshotIdentity": mode } } },
        "status": { "phase": "Ready", "uniqueId": unique_id },
    })
}

/// A policy that `spec` is merged into, and the repository it writes to.
fn world(unique_id: &str, mode: &str, spec: Value) -> Vec<(&'static str, Value)> {
    let policy = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    let mut policy = serde_json::to_value(policy).unwrap();
    policy["metadata"]["finalizers"] = json!([crate::consts::POLICY_CLEANUP_FINALIZER]);
    policy["spec"]
        .as_object_mut()
        .unwrap()
        .extend(spec.as_object().unwrap().clone());
    vec![
        ("repositories", server_repository(unique_id, mode)),
        ("snapshotpolicies", policy),
    ]
}

fn assert_says(writes: &Writes, want: &str, part: &str) {
    let (status, reason, message) =
        written_condition(writes, "Ready").unwrap_or_else(|| panic!("no Ready in {writes:?}"));
    assert_eq!(status, "False");
    assert_eq!(reason, want);
    assert!(message.contains(part), "{part}: {message}");
}

#[tokio::test]
async fn a_policy_and_a_backup_say_why_the_repository_is_unusable() {
    let moved = world("kopia-server:https://old:51515", "PerPolicy", json!({}));
    let here = format!("kopia-server:{URL}");
    let misfit = world(
        &here,
        "Login",
        json!({ "upload": { "maxParallelSnapshots": 2 } }),
    );
    let cases = [
        (
            moved,
            REPOSITORY_ACCESS_INVALID_REASON,
            "allow-server-url-change",
        ),
        (misfit, "KopiaServerNotAllowed", "maxParallelSnapshots"),
    ];
    for (objects, reason, part) in cases {
        let policy = serde_json::from_value(objects[1].1.clone()).unwrap();
        let (ctx, writes) = recording_context(objects.clone());
        let err = crate::snapshot_policy::reconcile(Arc::new(policy), Arc::new(ctx))
            .await
            .expect_err("the repository cannot be used");
        assert!(err.repository_unusable().is_some(), "{err:?}");
        assert_says(&writes, reason, part);

        let run = snapshot(json!({}), json!({}));
        let mut objects = objects;
        objects.push(("snapshots", run.clone()));
        let (ctx, writes) = recording_context(objects);
        let run = Arc::new(serde_json::from_value(run).unwrap());
        let err = crate::snapshot::reconcile(run, Arc::new(ctx))
            .await
            .expect_err("the repository cannot be used");
        assert!(err.repository_unusable().is_some(), "{err:?}");
        assert_says(&writes, reason, part);
        let writes = writes.lock().unwrap();
        assert!(!writes.iter().any(|(_, path, _)| path.contains("/jobs")));
    }
}

/// The change of URL is acknowledged, and the repository still says `Ready`: its first
/// connect to the new server has not even started. Nothing may go there before that.
#[tokio::test]
async fn nothing_starts_against_a_url_before_its_first_connect() {
    let mut objects = world("kopia-server:https://old:51515", "PerPolicy", json!({}));
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    objects[0].1["metadata"]["annotations"] = json!({ key: URL });
    let run = snapshot(json!({}), json!({}));
    let restore = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "billing", "uid": "uid-r" },
        "spec": { "source": { "fromPolicy": { "name": "pg" } },
                  "target": { "pvcRef": { "name": "data" } } },
    });
    objects.push(("snapshots", run.clone()));
    objects.push(("restores", restore.clone()));

    let (ctx, writes) = recording_context(objects.clone());
    let run = Arc::new(serde_json::from_value(run).unwrap());
    let backup = crate::snapshot::reconcile(run, Arc::new(ctx)).await;
    backup.expect_err("a backup waits");
    assert_says(&writes, REPOSITORY_ACCESS_INVALID_REASON, "no connect");
    let (ctx, more) = recording_context(objects);
    let restore = Arc::new(serde_json::from_value(restore).unwrap());
    let restore = crate::restore::reconcile(restore, Arc::new(ctx)).await;
    restore.expect_err("a restore waits");
    assert_says(&more, REPOSITORY_ACCESS_INVALID_REASON, "no connect");
    for writes in [writes, more] {
        let writes = writes.lock().unwrap();
        assert!(!writes.iter().any(|(_, path, _)| path.contains("/jobs")));
    }
}

/// `pg` of the namespace `billing` uses a Repository of `team-a`, whose owner decides
/// where the password goes. Whatever needs credentials says why it has none.
#[tokio::test]
async fn a_server_repository_of_another_namespace_is_refused_with_the_way_out() {
    let reference = json!({ "repository": { "name": "nas", "namespace": "team-a" } });
    let mut objects = world(&format!("kopia-server:{URL}"), "PerPolicy", reference);
    objects[0].1["metadata"]["namespace"] = json!("team-a");
    objects[1].1["metadata"]["uid"] = json!("uid-pg");
    let run = snapshot(json!({}), json!({}));
    let done = json!({
        "phase": "Succeeded",
        "snapshot": { "kopiaSnapshotID": "k1", "identity": {
            "username": "pg", "hostname": "billing", "sourcePath": "/pvc/data" } },
    });
    let pinned = snapshot(json!({ "pin": true }), done);
    let restore = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "billing", "uid": "uid-r" },
        "spec": { "source": { "fromPolicy": { "name": "pg" } },
                  "target": { "pvcRef": { "name": "data" } } },
    });
    let check = |writes: &Writes, condition: &str| {
        let (status, reason, message) = written_condition(writes, condition)
            .unwrap_or_else(|| panic!("no {condition} in {writes:?}"));
        assert_eq!(
            (status.as_str(), reason.as_str()),
            ("False", "KopiaServerNotAllowed")
        );
        for part in ["Repository team-a/nas", "ClusterRepository"] {
            assert!(message.contains(part), "{part}: {message}");
        }
        let writes = writes.lock().unwrap();
        assert!(!writes.iter().any(|(_, path, _)| path.contains("/jobs")));
    };

    let policy = serde_json::from_value(objects[1].1.clone()).unwrap();
    let (ctx, writes) = recording_context(objects.clone());
    let result = crate::snapshot_policy::reconcile(Arc::new(policy), Arc::new(ctx)).await;
    result.expect_err("the policy");
    check(&writes, "Ready");
    for (run, condition) in [(run, "Ready"), (pinned, crate::consts::PINNED_CONDITION)] {
        let mut objects = objects.clone();
        objects.push(("snapshots", run.clone()));
        let (ctx, writes) = recording_context(objects);
        let run = Arc::new(serde_json::from_value(run).unwrap());
        let result = crate::snapshot::reconcile(run, Arc::new(ctx)).await;
        result.expect_err(condition);
        check(&writes, condition);
    }
    objects.push(("restores", restore.clone()));
    let (ctx, writes) = recording_context(objects);
    let restore = Arc::new(serde_json::from_value(restore).unwrap());
    let result = crate::restore::reconcile(restore, Arc::new(ctx)).await;
    result.expect_err("the restore");
    check(&writes, "Ready");
}
