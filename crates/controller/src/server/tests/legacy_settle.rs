//! #887 final review: a legacy web-UI server object that cannot be reaped is
//! retried until it is gone and shown on the repository's status; ownership
//! is decided by UID alone; and a deleted generated-password Secret is
//! announced.

use super::*;
use std::sync::{Arc, Mutex};

use http::StatusCode;

use super::super::reconcile::{ServerOutcome, ServerReconcileCtx, reconcile_server};
use super::super::settle::{
    legacy_reap_conditions, server_password_regenerated_message, settle_server,
};
use crate::consts::{
    CLUSTER_REPOSITORY_UID_LABEL, LEGACY_SERVER_OBJECTS_REAPED_CONDITION,
    LEGACY_SERVER_REAP_FAILED_REASON, SERVER_PASSWORD_REGENERATED_REASON,
};
use crate::error::Error;

/// `(method, path, body)` of every request.
type Log = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

/// What the mock holds: `(path suffix, object metadata)` per legacy object.
type Objects = Vec<(String, serde_json::Value)>;

/// GET of a listed object answers it; every other GET is a 404. DELETE
/// answers `delete_status` (200, or a 403 Status). A GET/PATCH of the
/// repository answers a `Repository` carrying `conditions`. Events are echoed.
fn apiserver(log: Log, objects: Objects, delete_status: u16) -> kube::Client {
    kopiur_testkit::routed_client("apps", move |req| {
        log.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone(), req.body.clone()));
        let path = req.path.as_str();
        if path.contains("/repositories/") {
            return (StatusCode::OK, repository_json());
        }
        match req.method.as_str() {
            "GET" => match objects.iter().find(|(suffix, _)| path.ends_with(suffix)) {
                Some((_, meta)) => (StatusCode::OK, serde_json::json!({ "metadata": meta })),
                None => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
            },
            "DELETE" if delete_status == 403 => (
                StatusCode::FORBIDDEN,
                kopiur_testkit::status_body(403, "Forbidden", "secrets is forbidden"),
            ),
            "DELETE" => (
                StatusCode::OK,
                serde_json::json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }),
            ),
            "POST" => (StatusCode::CREATED, req.body.clone()),
            _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
        }
    })
}

fn repository_json() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
        "metadata": {
            "name": "r", "namespace": "apps", "uid": "uid-repo", "generation": 2,
            "resourceVersion": "5",
        },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "s" } },
        },
        "status": { "server": { "namespace": "apps" } },
    })
}

fn repository() -> kopiur_api::Repository {
    serde_json::from_value(repository_json()).expect("repository")
}

/// Metadata of an object owned through an owner reference with `uid`.
fn owned_by_ref(name: &str, uid: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name, "namespace": "apps", "uid": format!("obj-{name}"),
        "ownerReferences": [{ "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Repository", "name": "r", "uid": uid }],
    })
}

/// Metadata of an object marked ONLY by the ClusterRepository UID label.
fn owned_by_label(name: &str, uid: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name, "namespace": "apps", "uid": format!("obj-{name}"),
        "labels": { CLUSTER_REPOSITORY_UID_LABEL: uid },
    })
}

fn deletes(log: &Log) -> Vec<String> {
    log.lock()
        .expect("log")
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.clone())
        .collect()
}

/// T7: a `ClusterRepository` cannot be an owner reference, so its server's
/// objects carry only its UID label. That label alone makes them ours; the
/// same name under ANOTHER repository's UID label is left alone.
#[tokio::test]
async fn the_cluster_repository_uid_label_alone_decides_ownership() {
    let instance = "c".repeat(60);
    let object = format!("{instance}-kopia-ui");
    let log: Log = Arc::default();
    let client = apiserver(
        log.clone(),
        vec![
            (
                format!("/deployments/{object}"),
                owned_by_label(&object, "uid-crepo"),
            ),
            (
                format!("/configmaps/{object}"),
                owned_by_label(&object, "uid-another-crepo"),
            ),
        ],
        200,
    );
    let reap = reap_legacy_server_objects(&client, "apps-label", &instance, "uid-crepo").await;
    assert!(reap.unsettled.is_none(), "{reap:?}");
    assert_eq!(
        deletes(&log),
        [format!(
            "/apis/apps/v1/namespaces/apps-label/deployments/{object}"
        )],
        "ours by label is reaped; another UID's is not"
    );
}

/// F3: a 403 on the delete leaves the sweep UNSETTLED, with an error that
/// says what is left, why it matters and both fixes; every other object is
/// still attempted; and the sweep is not memoized as done.
#[tokio::test]
async fn a_forbidden_reap_is_unsettled_actionable_and_not_memoized() {
    let instance = "f".repeat(60);
    let object = format!("{instance}-kopia-ui");
    let mirror = format!("{instance}-kopia-ui-repo-creds");
    let objects = || {
        vec![
            (
                format!("/deployments/{object}"),
                owned_by_ref(&object, "uid-repo"),
            ),
            (
                format!("/secrets/{mirror}"),
                owned_by_ref(&mirror, "uid-repo"),
            ),
        ]
    };
    let log: Log = Arc::default();
    let reap = reap_legacy_server_objects(
        &apiserver(log.clone(), objects(), 403),
        "apps-forbidden",
        &instance,
        "uid-repo",
    )
    .await;
    let err = reap.unsettled.expect("the sweep did not settle");
    assert!(matches!(err, Error::MissingDependency(_)), "{err:?}");
    let msg = err.to_string();
    assert!(
        msg.contains(&format!("Deployment `apps-forbidden/{object}`")),
        "what: {msg}"
    );
    assert!(msg.contains("HTTP 403"), "why: {msg}");
    assert!(msg.contains("credentials"), "why it matters: {msg}");
    assert!(msg.contains(crate::consts::KOPIA_UI_FLAG), "fix 1: {msg}");
    assert!(
        msg.contains(&format!(
            "kubectl delete deployment {object} -n apps-forbidden"
        )),
        "fix 2: {msg}"
    );
    assert_eq!(deletes(&log).len(), 2, "both objects were attempted");

    // The next reconcile sweeps again, and settles once the delete is allowed.
    let retry: Log = Arc::default();
    let reap = reap_legacy_server_objects(
        &apiserver(retry.clone(), objects(), 200),
        "apps-forbidden",
        &instance,
        "uid-repo",
    )
    .await;
    assert!(reap.unsettled.is_none(), "{reap:?}");
    assert_eq!(deletes(&retry).len(), 2, "not memoized as done");
}

fn teardown_ctx<'a>(
    client: &'a kube::Client,
    instance: &'a str,
    repo: &'a kopiur_api::Repository,
) -> ServerReconcileCtx<'a> {
    ServerReconcileCtx {
        client,
        instance,
        backend: &repo.spec.backend,
        encryption: repo.spec.encryption.as_ref().expect("direct storage"),
        // No server desired, one observed: the plan is a teardown.
        server: None,
        read_only_mode: false,
        target_namespace: None,
        observed_namespace: Some("apps".into()),
        owner: Some(crate::io::owner_ref_for(repo, "Repository").expect("owner")),
        extra_labels: BTreeMap::new(),
        repo_namespace: Some("apps".into()),
        operator_namespace: None,
        is_cluster: false,
        image: "img",
        image_pull_policy: None,
        image_pull_secrets: &[],
        service_account: None,
    }
}

/// F3: a teardown whose legacy sweep fails is NOT `Cleared`. Clearing
/// `status.server` was the last time anything looked for those objects, so
/// they were orphaned for good; now the status is kept, the repository shows
/// the reason as a condition, and the reconcile returns the error (so it is
/// retried and published as a Warning Event).
#[tokio::test]
async fn a_teardown_with_unreaped_legacy_objects_keeps_the_status_and_retries() {
    let instance = "t".repeat(60);
    let object = format!("{instance}-kopia-ui");
    let repo = repository();
    let log: Log = Arc::default();
    // Only the LEGACY Deployment's delete is forbidden; the current-name
    // objects are simply absent (404), which their by-name deletes tolerate.
    let legacy_path = format!("/deployments/{object}");
    let seen = log.clone();
    let legacy_meta = owned_by_ref(&object, "uid-repo");
    let client = kopiur_testkit::routed_client("apps", move |req| {
        seen.lock()
            .expect("log")
            .push((req.method.clone(), req.path.clone(), req.body.clone()));
        let path = req.path.as_str();
        match req.method.as_str() {
            _ if path.contains("/repositories/") => (StatusCode::OK, repository_json()),
            "GET" if path.ends_with(&legacy_path) => (
                StatusCode::OK,
                serde_json::json!({ "metadata": legacy_meta }),
            ),
            "DELETE" if path.ends_with(&legacy_path) => (
                StatusCode::FORBIDDEN,
                kopiur_testkit::status_body(403, "Forbidden", "deployments is forbidden"),
            ),
            "POST" => (StatusCode::CREATED, req.body.clone()),
            _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
        }
    });
    let reconciled = reconcile_server(&teardown_ctx(&client, &instance, &repo))
        .await
        .expect("the current objects are gone; only the legacy sweep failed");
    assert_eq!(reconciled.outcome, ServerOutcome::TeardownIncomplete);
    assert!(reconciled.legacy.unsettled.is_some());

    let ctx = crate::context::Context::test_context(client.clone());
    let api: kube::Api<kopiur_api::Repository> = kube::Api::namespaced(client, "apps");
    let err = settle_server(&ctx, &api, &repo, reconciled)
        .await
        .expect_err("an incomplete teardown is retried");
    assert!(matches!(err, Error::MissingDependency(_)), "{err:?}");

    let log = log.lock().expect("log");
    let status_patches: Vec<&serde_json::Value> = log
        .iter()
        .filter(|(m, p, _)| m == "PATCH" && p.ends_with("/repositories/r/status"))
        .map(|(_, _, b)| b)
        .collect();
    assert!(
        !status_patches
            .iter()
            .any(|b| b["status"].get("server").is_some()),
        "status.server must not be cleared: {status_patches:?}"
    );
    let condition = status_patches
        .iter()
        .filter_map(|b| b["status"]["conditions"].as_array())
        .flatten()
        .find(|c| c["type"] == LEGACY_SERVER_OBJECTS_REAPED_CONDITION)
        .expect("the reason is on the repository's status");
    assert_eq!(condition["status"], "False");
    assert_eq!(condition["reason"], LEGACY_SERVER_REAP_FAILED_REASON);
    assert!(
        condition["message"]
            .as_str()
            .unwrap_or_default()
            .contains("kubectl delete deployment"),
        "{condition}"
    );
}

#[test]
fn the_legacy_cleanup_condition_appears_only_on_failure_and_heals() {
    let err = Error::MissingDependency("may not delete X".into());
    // A repository that never failed a sweep never grows the condition.
    assert_eq!(legacy_reap_conditions(&[], None, Some(1)), None);
    let failed = legacy_reap_conditions(&[], Some(&err), Some(1)).expect("a transition");
    let c = &failed[0];
    assert_eq!(
        (c.type_.as_str(), c.status.as_str(), c.reason.as_str()),
        (
            LEGACY_SERVER_OBJECTS_REAPED_CONDITION,
            "False",
            LEGACY_SERVER_REAP_FAILED_REASON
        )
    );
    assert!(c.message.contains("may not delete X"), "{}", c.message);
    // The same failure again writes nothing; a different one does.
    assert_eq!(legacy_reap_conditions(&failed, Some(&err), Some(1)), None);
    let other = Error::MissingDependency("may not delete Y".into());
    assert!(legacy_reap_conditions(&failed, Some(&other), Some(1)).is_some());
    // Settled: healed once, then silent.
    let healed = legacy_reap_conditions(&failed, None, Some(1)).expect("a transition");
    assert_eq!(healed[0].status, "True");
    assert_eq!(legacy_reap_conditions(&healed, None, Some(1)), None);
}

/// F14: deleting the pre-#887 generated-password Secret leaves the server on
/// a NEW generated password. That is reported by the sweep and announced as
/// one Normal Event on the repository.
#[tokio::test]
async fn a_deleted_legacy_password_secret_is_announced() {
    let instance = "p".repeat(60);
    let secret = format!("{instance}-kopia-ui-auth");
    let repo = repository();
    let log: Log = Arc::default();
    let client = apiserver(
        log.clone(),
        vec![(
            format!("/secrets/{secret}"),
            owned_by_ref(&secret, "uid-repo"),
        )],
        200,
    );
    let legacy = reap_legacy_server_objects(&client, "apps-rotate", &instance, "uid-repo").await;
    assert_eq!(
        legacy.rotated_password_from.as_deref(),
        Some(secret.as_str())
    );
    assert!(legacy.unsettled.is_none());

    let ctx = crate::context::Context::test_context(client.clone());
    let api: kube::Api<kopiur_api::Repository> = kube::Api::namespaced(client, "apps");
    super::super::settle::record_legacy_reap(&ctx, &api, &repo, &legacy).await;
    let log = log.lock().expect("log");
    let events: Vec<&serde_json::Value> = log
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.ends_with("/events"))
        .map(|(_, _, b)| b)
        .collect();
    assert_eq!(events.len(), 1, "{log:?}");
    assert_eq!(events[0]["reason"], SERVER_PASSWORD_REGENERATED_REASON);
    assert_eq!(events[0]["type"], "Normal");
    let note = events[0]["note"].as_str().unwrap_or_default();
    assert!(note.contains(&secret), "{note}");
    assert!(note.contains("NEW generated password"), "{note}");
    assert!(note.contains("status.server.generatedSecretRef"), "{note}");
    assert_eq!(note, server_password_regenerated_message(&secret));
}
