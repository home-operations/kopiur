//! A fan-out policy over repositories that are not equally usable, through a whole
//! reconcile.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::test_fixtures::{Writes, policy, recording_context, written_condition};

const URL: &str = "https://kopia:51515";

fn repository(name: &str, spec: Value, unique_id: &str) -> (&'static str, Value) {
    let object = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
        "metadata": { "name": name, "namespace": "billing", "uid": format!("uid-{name}") },
        "spec": spec, "status": { "phase": "Ready", "uniqueId": unique_id },
    });
    ("repositories", object)
}

fn disk() -> (&'static str, Value) {
    let spec = json!({ "backend": { "s3": { "bucket": "b" } },
                       "encryption": { "passwordSecretRef": { "name": "pw" } } });
    repository("disk", spec, "9f3a")
}

fn server(unique_id: &str) -> (&'static str, Value) {
    let spec = json!({ "backend": { "kopiaServer": {
        "url": URL,
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login" } } } } });
    repository("nas", spec, unique_id)
}

/// One pass of a policy that writes to `nas` and `disk`, in this order.
async fn pass(repositories: [(&'static str, Value); 2], status: Value) -> Writes {
    let mut object = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    object.metadata.uid = Some("uid-pg".into());
    object.metadata.finalizers = Some(vec![crate::consts::POLICY_CLEANUP_FINALIZER.into()]);
    object.spec.repository = None;
    object.spec.repositories =
        serde_json::from_value(json!([{ "name": "nas" }, { "name": "disk" }])).unwrap();
    object.status = serde_json::from_value(status).unwrap();
    let mut objects = repositories.to_vec();
    objects.push(("snapshotpolicies", serde_json::to_value(&object).unwrap()));
    let (ctx, writes) = recording_context(objects);
    crate::snapshot_policy::reconcile(Arc::new(object), Arc::new(ctx))
        .await
        .expect("one repository can be used");
    writes
}

/// `<repository> <username>@<hostname>` of every member in the last status mirror.
fn mirrored(writes: &Writes) -> Vec<String> {
    let writes = writes.lock().unwrap();
    let members = writes
        .iter()
        .rev()
        .find_map(|(_, _, body)| {
            body["status"]["resolved"]["repositories"]
                .as_array()
                .cloned()
        })
        .unwrap_or_else(|| panic!("no mirror in {writes:?}"));
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    members
        .iter()
        .map(|m| {
            let id = &m["identity"];
            let (name, user, host) = (&m["repository"]["name"], &id["username"], &id["hostname"]);
            format!("{} {}@{}", text(name), text(user), text(host))
        })
        .collect()
}

#[tokio::test]
async fn a_direct_and_a_server_repository_work_together() {
    let here = format!("kopia-server:{URL}");
    let writes = pass([server(&here), disk()], json!({})).await;
    assert_eq!(mirrored(&writes), ["nas pg@billing", "disk pg@billing"]);
    assert_eq!(written_condition(&writes, "Ready").unwrap().0, "True");
}

/// The server's URL changed and nobody acknowledged it. `disk` keeps working, the policy
/// says what is wrong with `nas`, and the identity `nas` was last backed up under stays:
/// the check for changed identities compares with it.
#[tokio::test]
async fn an_unusable_member_is_reported_and_does_not_stop_the_others() {
    let stored = json!({ "resolved": {
        "sources": [],
        "repositories": [{ "repository": { "name": "nas" },
                           "identity": { "username": "earlier", "hostname": "billing" } }] } });
    let moved = server("kopia-server:https://old:51515");
    let writes = pass([moved, disk()], stored).await;
    assert_eq!(
        mirrored(&writes),
        ["nas earlier@billing", "disk pg@billing"]
    );
    for condition in ["RepositoriesReady", "Ready"] {
        let (status, _, message) = written_condition(&writes, condition).expect(condition);
        assert_eq!(status, "False", "{condition}");
        assert!(message.contains("Repository/billing/nas: "), "{message}");
        assert!(message.contains("allow-server-url-change"), "{message}");
        assert!(!message.contains("billing/disk"), "{message}");
    }
}

/// With nothing left to work against, it is parked and still says why.
#[tokio::test]
async fn only_unusable_members_park_the_policy_with_the_reason() {
    let broken = repository(
        "disk",
        json!({ "backend": { "s3": { "bucket": "b" } } }),
        "9f3a",
    );
    let moved = server("kopia-server:https://old:51515");
    let writes = pass([moved, broken], json!({})).await;
    let (status, reason, message) = written_condition(&writes, "RepositoriesReady").unwrap();
    assert_eq!(status, "False", "{reason}");
    for part in ["allow-server-url-change", "spec.encryption"] {
        assert!(message.contains(part), "{part}: {message}");
    }
}
