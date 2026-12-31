//! Identity guards around a repository behind a kopia server, where kopia may
//! record a policy under another name than its own.

use super::*;

const KINDS: [&str; 2] = ["Repository", "ClusterRepository"];
const ACK: &str = "kopiur.home-operations.com/allow-identity-change";

/// `backend.kopiaServer` in `mode`, logging in as `username@hostname`.
fn server(mode: &str, username: &str, hostname: &str) -> Value {
    json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": username, "hostname": hostname,
                   "passwordSecretRef": { "name": "login", "namespace": "kopia-system" } },
        "snapshotIdentity": mode,
    } })
}

fn repo_spec(kind: &str, backend: Value) -> Value {
    let mut spec = json!({ "backend": backend });
    if backend_is_direct(&spec) {
        spec["encryption"] = json!({ "passwordSecretRef": { "name": "pw" } });
    }
    if kind == "ClusterRepository" {
        spec["allowedNamespaces"] = json!({ "all": true });
    }
    spec
}

fn backend_is_direct(spec: &Value) -> bool {
    spec["backend"].get("kopiaServer").is_none()
}

/// Policy `billing/pg` with an explicit identity: an `identityDefaults` edit would
/// not touch it, but the login replaces its name all the same.
fn pinned_policy(kind: &str, history: bool) -> Client {
    let status = match history {
        true => json!({ "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z" }),
        false => json!({}),
    };
    let mut repository = json!({ "kind": kind, "name": "nas" });
    if kind == "Repository" {
        repository["namespace"] = json!("media");
    }
    mock_list_client(json!({ "items": [{
        "metadata": { "name": "pg", "namespace": "billing" },
        "spec": {
            "repository": repository,
            "identity": { "username": "pg", "hostname": "billing" },
            "sources": [{ "pvc": { "name": "data" } }],
        },
        "status": status,
    }] }))
}

fn repo_update(kind: &str, old: Value, new: Value, ack: bool) -> AdmissionRequest<DynamicObject> {
    let namespace = (kind == "Repository").then_some("media");
    let review = Review::update(kind, "nas", namespace, new, old);
    match ack {
        true => review.annotations(json!({ ACK: "yes" })).request(),
        false => review.request(),
    }
}

/// The edits that rename every policy, in either direction.
fn renames() -> Vec<(&'static str, Value, Value)> {
    let per_policy = server("PerPolicy", "kopiur", "cluster-a");
    let login = server("Login", "kopiur", "cluster-a");
    vec![
        ("to Login", per_policy.clone(), login.clone()),
        ("to PerPolicy", login.clone(), per_policy),
        (
            "login username",
            login.clone(),
            server("Login", "backup", "cluster-a"),
        ),
        (
            "login hostname",
            login,
            server("Login", "kopiur", "cluster-b"),
        ),
    ]
}

#[tokio::test]
async fn renaming_every_policy_needs_the_acknowledgement() {
    for kind in KINDS {
        for (what, old, new) in renames() {
            let (old, new) = (repo_spec(kind, old), repo_spec(kind, new));
            let update = |ack| repo_update(kind, old.clone(), new.clone(), ack);

            let client = pinned_policy(kind, true);
            let denied = dispatch(&update(false), Some(&client)).await;
            assert!(!denied.allowed, "{kind}, {what}");
            for needle in ["billing/pg", "snapshotIdentity or login", ACK] {
                assert!(
                    denied.result.message.contains(needle),
                    "{kind}, {what}: {needle}"
                );
            }

            let acked = dispatch(&update(true), Some(&client)).await;
            assert!(acked.allowed, "{kind}, {what}: {}", acked.result.message);
            let warnings = acked.warnings.unwrap_or_default();
            assert!(
                warnings.iter().any(|w| w.contains("billing/pg")),
                "{kind}, {what}: {warnings:?}"
            );

            let unused = pinned_policy(kind, false);
            let free = dispatch(&update(false), Some(&unused)).await;
            assert!(free.allowed, "{kind}, {what}: {}", free.result.message);
        }
    }
}

/// Edits that leave every recorded name alone.
#[tokio::test]
async fn other_server_edits_need_no_acknowledgement() {
    for kind in KINDS {
        for mode in ["PerPolicy", "Login"] {
            let old = server(mode, "kopiur", "cluster-a");
            let mut other_password = old.clone();
            other_password["kopiaServer"]["login"]["passwordSecretRef"]["name"] = json!("new");
            let mut other_trust = old.clone();
            other_trust["kopiaServer"]["trust"] = json!({ "caBundle": { "name": "ca" } });
            let mut edits = vec![other_password, other_trust];
            if mode == "PerPolicy" {
                // There the login only opens the connection.
                edits.push(server(mode, "backup", "cluster-b"));
            }
            for new in edits {
                let req = repo_update(
                    kind,
                    repo_spec(kind, old.clone()),
                    repo_spec(kind, new.clone()),
                    false,
                );
                let resp = dispatch(&req, Some(&pinned_policy(kind, true))).await;
                assert!(resp.allowed, "{kind} {new}: {}", resp.result.message);
                assert_eq!(resp.warnings, None, "{kind} {new}");
            }
        }
    }
}

/// The API server holding `Repository billing/nas` on `backend`, and `policies`.
fn cluster(backend: Value, policies: Value) -> Client {
    mock_path_client(vec![
        (
            "/repositories/nas",
            json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
                "metadata": { "name": "nas", "namespace": "billing" },
                "spec": repo_spec("Repository", backend),
            }),
        ),
        ("/snapshotpolicies", json!({ "items": policies })),
    ])
}

fn mock_path_client(routes: Vec<(&'static str, Value)>) -> Client {
    kopiur_testkit::path_client(routes, "billing")
}

fn backends() -> [Value; 3] {
    [
        json!({ "s3": { "bucket": "b", "endpoint": "s3.local" } }),
        server("PerPolicy", "kopiur", "cluster-a"),
        server("Login", "kopiur", "cluster-a"),
    ]
}

fn policy_spec(source: Value, identity: Value) -> Value {
    json!({ "repository": { "name": "nas" }, "sources": [source], "identity": identity })
}

/// The status the controller writes, whatever the repository records.
fn pinned_status() -> Value {
    json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    })
}

/// The policy guard answers alike on every backend, down to the message: whatever
/// changes a recorded name also changes the name or path the policy gives itself.
#[tokio::test]
async fn a_policy_edit_forks_on_a_server_exactly_when_it_forks_on_storage() {
    let pvc = json!({ "pvc": { "name": "data" } });
    let moved = json!({ "pvc": { "name": "data" }, "sourcePathOverride": "/old" });
    let selector = |strategy: &str| {
        json!({ "pvcSelector": { "labelSelector": { "matchLabels": { "a": "b" } } },
                "sourcePathStrategy": strategy })
    };
    let own = json!({});
    for (what, old, new, forks) in [
        (
            "unchanged",
            policy_spec(pvc.clone(), own.clone()),
            policy_spec(pvc.clone(), own.clone()),
            false,
        ),
        (
            "hostname",
            policy_spec(pvc.clone(), own.clone()),
            policy_spec(pvc.clone(), json!({ "hostname": "payments" })),
            true,
        ),
        (
            "username",
            policy_spec(pvc.clone(), own.clone()),
            policy_spec(pvc.clone(), json!({ "username": "db" })),
            true,
        ),
        (
            "path",
            policy_spec(pvc, own.clone()),
            policy_spec(moved, own.clone()),
            true,
        ),
        (
            "selector hostname",
            policy_spec(selector("PvcName"), own.clone()),
            policy_spec(selector("PvcName"), json!({ "hostname": "payments" })),
            true,
        ),
        (
            "selector paths",
            policy_spec(selector("PvcName"), own.clone()),
            policy_spec(selector("PvcNamespacedName"), own),
            true,
        ),
    ] {
        let mut messages = Vec::new();
        for backend in backends() {
            let req = Review::update(
                "SnapshotPolicy",
                "pg",
                Some("billing"),
                new.clone(),
                old.clone(),
            )
            .old_status(pinned_status())
            .request();
            let resp = dispatch(&req, Some(&cluster(backend.clone(), json!([])))).await;
            assert_eq!(
                !resp.allowed, forks,
                "{what} on {backend}: {}",
                resp.result.message
            );
            messages.push(resp.result.message);
        }
        assert!(
            messages.iter().all(|m| *m == messages[0]),
            "{what}: {messages:?}"
        );
    }
}

/// Two policies collide exactly when kopia would record them under one name.
#[tokio::test]
async fn policies_collide_on_a_server_exactly_when_they_collide_on_storage() {
    let pvc = json!({ "pvc": { "name": "data" } });
    let existing = json!([{
        "metadata": { "name": "pg", "namespace": "billing" },
        "spec": policy_spec(pvc.clone(), json!({})),
    }]);
    for backend in backends() {
        for (identity, collides) in [(json!({}), false), (json!({ "username": "pg" }), true)] {
            let spec = policy_spec(pvc.clone(), identity.clone());
            let req = Review::create("SnapshotPolicy", "redis", Some("billing"), spec).request();
            let client = cluster(backend.clone(), existing.clone());
            let resp = dispatch(&req, Some(&client)).await;
            assert_eq!(
                !resp.allowed, collides,
                "{identity} on {backend}: {}",
                resp.result.message
            );
        }
    }
}
