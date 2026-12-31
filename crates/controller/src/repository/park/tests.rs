//! A parked repository is left alone: through the whole reconcile, on both kinds.

use std::sync::Arc;

use http::StatusCode;
use serde_json::{Value, json};

use super::*;
use crate::consts::SERVER_CLEANUP_FINALIZER;
use crate::repository::tests::fixtures::{self, Log, lines};

fn server() -> Value {
    json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login", "namespace": "logins" } },
    } })
}

fn s3() -> Value {
    json!({ "s3": { "bucket": "b" } })
}

/// `(what, spec changes, status.uniqueId, expected reason, expected message part)`.
type Case = (&'static str, Value, Value, &'static str, &'static str);

/// Everything that must be parked. `encryption: null` removes the fixture's block.
fn cases() -> Vec<Case> {
    let invalid = REPOSITORY_ACCESS_INVALID_REASON;
    vec![
        (
            "a server at a URL nobody acknowledged",
            json!({ "backend": server(), "encryption": null }),
            json!("kopia-server:https://old:51515"),
            invalid,
            "allow-server-url-change: https://kopia:51515",
        ),
        (
            "a server with a pin nobody can read",
            json!({ "backend": server(), "encryption": null }),
            json!("kopia-server:"),
            invalid,
            "does not hold a readable server URL",
        ),
        (
            "storage without a password",
            json!({ "backend": s3(), "encryption": null }),
            json!("9f3a"),
            invalid,
            "spec.encryption is missing",
        ),
        (
            "a bare path without a password, which would connect in-process",
            json!({ "encryption": null }),
            json!("9f3a"),
            invalid,
            "spec.encryption is missing",
        ),
        (
            "a server beside fields it cannot honor",
            json!({ "backend": server(), "create": { "enabled": true } }),
            json!(""),
            invalid,
            "spec.create does not work with spec.backend.kopiaServer",
        ),
        (
            "storage swapped for a server",
            json!({ "backend": server(), "encryption": null }),
            json!("9f3a"),
            invalid,
            "status.uniqueId \"9f3a\"",
        ),
        (
            "a server swapped for storage",
            json!({ "backend": s3() }),
            json!("kopia-server:https://kopia:51515"),
            invalid,
            "status.uniqueId \"kopia-server:https://kopia:51515\"",
        ),
    ]
}

/// Reconcile and return every request made.
async fn requests<R, F>(repo: R, run: impl FnOnce(Arc<R>, Arc<Context>) -> F) -> Log
where
    R: RepoObject,
    F: Future<Output = Result<Action>>,
{
    let log = Log::default();
    let object = serde_json::to_value(&repo).unwrap();
    let client =
        fixtures::recording_client(log.clone(), move |_, _| (StatusCode::OK, object.clone()));
    let ctx = Arc::new(Context::test_context(client));
    run(Arc::new(repo), ctx)
        .await
        .expect("a parked pass succeeds");
    log
}

/// The pass wrote its own status and Events, and touched nothing else: no Job, no
/// Secret, no Maintenance, no finalizer.
fn assert_left_alone(log: &Log, what: &str, reason: &str, needle: &str) {
    let writes: Vec<String> = lines(log)
        .into_iter()
        .filter(|l| !l.starts_with("GET ") && !l.contains("/events"))
        .collect();
    assert_eq!(writes.len(), 1, "{what}: {writes:?}");
    assert!(
        writes[0].starts_with("PATCH ") && writes[0].ends_with("/status"),
        "{what}: {writes:?}"
    );
    for line in lines(log) {
        for other in [
            "/jobs",
            "/secrets",
            "/maintenances",
            "/configmaps",
            "/snapshots",
        ] {
            assert!(!line.contains(other), "{what}: {line}");
        }
    }
    let log = log.lock().unwrap();
    let body = &log
        .iter()
        .find(|s| s.line.ends_with("/status"))
        .unwrap()
        .body["status"];
    // Neither the phase nor the pin is rewritten.
    assert_eq!(body.get("phase"), None, "{what}: {body}");
    assert_eq!(body.get("uniqueId"), None, "{what}: {body}");
    let condition = |type_: &str| {
        let all = body["conditions"].as_array().unwrap();
        all.iter().find(|c| c["type"] == type_).unwrap().clone()
    };
    let ready = condition("Ready");
    assert_eq!(
        (&ready["status"], &ready["reason"]),
        (&json!("False"), &json!(reason)),
        "{what}"
    );
    assert!(
        ready["message"].as_str().unwrap().contains(needle),
        "{what}: {ready}"
    );
    assert_eq!(condition("Stalled")["status"], "True", "{what}");
}

#[tokio::test]
async fn a_parked_repository_is_not_created_unmanaged_or_released() {
    for (what, spec, unique_id, reason, needle) in cases() {
        let status = json!({ "phase": "Ready", "uniqueId": unique_id });
        let repo = fixtures::namespaced(spec.clone(), status.clone());
        let log = requests(repo, crate::repository::reconcile).await;
        assert_left_alone(&log, what, reason, needle);

        let mut repo = fixtures::cluster(spec, status);
        repo.metadata.finalizers = Some(vec![SERVER_CLEANUP_FINALIZER.into()]);
        let log = requests(repo, crate::cluster_repository::reconcile).await;
        assert_left_alone(&log, what, reason, needle);
    }
}

/// Deleting a repository nobody can read keeps its finalizer: the Jobs and copied
/// Secrets it guards could not be found. A readable one cleans up and goes.
#[tokio::test]
async fn deletion_releases_the_finalizer_only_when_the_spec_is_readable() {
    let deleting = |spec: Value| {
        let mut repo = fixtures::cluster(spec, json!({}));
        repo.metadata.finalizers = Some(vec![SERVER_CLEANUP_FINALIZER.into()]);
        repo.metadata.deletion_timestamp =
            serde_json::from_value(json!("2026-01-01T00:00:00Z")).unwrap();
        repo
    };
    let object = "PATCH /apis/kopiur.home-operations.com/v1alpha1/clusterrepositories/shared";

    let unreadable = deleting(json!({ "backend": s3(), "encryption": null }));
    let log = requests(unreadable, crate::cluster_repository::reconcile).await;
    assert_left_alone(
        &log,
        "unreadable",
        REPOSITORY_ACCESS_INVALID_REASON,
        "spec.encryption",
    );

    let server = deleting(json!({ "backend": server(), "encryption": null }));
    let log = requests(server, crate::cluster_repository::reconcile).await;
    let lines = lines(&log);
    assert!(lines.iter().any(|l| l == object), "{lines:?}");
    // Its Jobs are looked for beside the login Secret.
    assert!(
        lines.iter().any(|l| l.contains("/namespaces/logins/jobs/")),
        "{lines:?}"
    );
}

#[test]
fn a_kopia_server_is_not_parked() {
    let spec = json!({ "backend": server(), "encryption": null });
    let acknowledged = |mut meta: kube::api::ObjectMeta| {
        let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
        meta.annotations = Some([(key.into(), "https://kopia:51515".into())].into());
        meta
    };
    for (id, acked) in [
        ("", false),
        ("kopia-server:https://kopia:51515", false),
        ("kopia-server:https://old:51515", true),
        ("kopia-server:", true),
    ] {
        let status = json!({ "uniqueId": id });
        let mut repo = fixtures::namespaced(spec.clone(), status.clone());
        let mut cluster = fixtures::cluster(spec.clone(), status);
        if acked {
            repo.metadata = acknowledged(repo.metadata);
            cluster.metadata = acknowledged(cluster.metadata);
        }
        assert_eq!(park_verdict(repo.any()), None, "{id}");
        assert_eq!(park_verdict(cluster.any()), None, "{id}");
    }
}

#[test]
fn a_readable_repository_on_direct_storage_is_never_parked() {
    for spec in [json!({}), json!({ "backend": s3() })] {
        for id in ["", "9f3a"] {
            let status = json!({ "uniqueId": id });
            let repo = fixtures::namespaced(spec.clone(), status.clone());
            assert_eq!(park_verdict(repo.any()), None);
            assert_eq!(
                park_verdict(fixtures::cluster(spec.clone(), status).any()),
                None
            );
        }
    }
}

/// The `Repository` reconciler never re-checked storage settings, so a stored
/// object that breaks a rule must keep reconciling.
#[test]
fn a_stored_storage_setting_that_breaks_a_rule_does_not_park() {
    let both = json!({ "s3": { "bucket": "b", "auth": {
        "secretRef": { "name": "s" }, "workloadIdentity": { "serviceAccountName": "sa" } } } });
    let repo = fixtures::namespaced(json!({ "backend": both }), json!({}));
    assert!(!validate::validate_repository(&repo.spec).is_empty());
    assert_eq!(park_verdict(repo.any()), None);
}
