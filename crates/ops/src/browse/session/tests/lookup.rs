//! Finding a repository's session Job across the `session-repo` label change
//! (#887): the Job NAME identifies a session, whatever label value the client
//! that created it stamped.

use super::*;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use http::StatusCode;
use kopiur_testkit::{SeenRequest, job_list_body, not_found_body, routed_client};

const NS: &str = "media";

/// A ClusterRepository name long enough that `ClusterRepository-<name>` is
/// over 63 characters: the previous client's label was the bare 63-byte cut,
/// today's is the hashed `label_value`, and the Job name is the same for both.
fn long_repo() -> String {
    "a".repeat(50)
}

/// The `session-repo` value the client before #887 stamped.
fn legacy_label_value(kind: RepositoryKind, name: &str) -> String {
    let mut v = format!("{}-{name}", kind.kind_str());
    v.truncate(63);
    v
}

fn session_job(name: &str, labels: &BTreeMap<String, String>) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": name, "namespace": NS, "uid": "job-uid", "labels": labels },
        "spec": { "template": { "spec": { "containers": [] } } }
    })
}

/// Whether `job`'s labels satisfy every `key=value` term of the request's
/// `labelSelector`, as the apiserver would decide.
fn selected(req: &SeenRequest, job: &serde_json::Value) -> bool {
    let selector = req.query_param("labelSelector").unwrap_or_default();
    selector.split(',').filter(|t| !t.is_empty()).all(|term| {
        let (key, value) = term.split_once('=').unwrap_or((term, ""));
        job["metadata"]["labels"][key].as_str() == Some(value)
    })
}

/// A Ready pod owned by the session Job `job_name`.
fn ready_pod(job_name: &str) -> serde_json::Value {
    serde_json::json!({
        "metadata": {
            "name": "session-pod",
            "namespace": NS,
            "ownerReferences": [{
                "apiVersion": "batch/v1", "kind": "Job",
                "name": job_name, "uid": "job-uid", "controller": true
            }]
        },
        "status": {
            "phase": "Running",
            "conditions": [{ "type": "Ready", "status": "True" }]
        }
    })
}

/// An apiserver holding exactly `job` (and its Ready pod) in [`NS`]: a GET by
/// name answers it, a LIST answers it only when the label selector matches, a
/// DELETE succeeds. Every request is logged as `METHOD path`.
fn apiserver_with(job: serde_json::Value, log: Arc<Mutex<Vec<String>>>) -> OpsCtx {
    let name = job["metadata"]["name"].as_str().unwrap().to_string();
    let pod = ready_pod(&name);
    let job_path = format!("/apis/batch/v1/namespaces/{NS}/jobs/{name}");
    let client = routed_client(NS, move |req| {
        log.lock()
            .unwrap()
            .push(format!("{} {}", req.method, req.path));
        match (req.method.as_str(), req.path.as_str()) {
            ("GET" | "DELETE", p) if p == job_path => (StatusCode::OK, job.clone()),
            ("GET", p) if p.ends_with("/jobs") => {
                let items: Vec<_> = selected(req, &job)
                    .then(|| job.clone())
                    .into_iter()
                    .collect();
                (StatusCode::OK, job_list_body(&items))
            }
            ("GET", p) if p.ends_with("/pods") => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": [pod]
                }),
            ),
            _ => (StatusCode::NOT_FOUND, not_found_body()),
        }
    });
    OpsCtx {
        client,
        namespace: NS.into(),
        scope: crate::ctx::Scope::Namespace(NS.into()),
        field_manager: "test".into(),
    }
}

async fn find(ctx: &OpsCtx, repo: &str) -> Option<Job> {
    find_session_job(ctx, NS, RepositoryKind::ClusterRepository, None, repo)
        .await
        .expect("the lookup succeeds")
}

/// The premise the regression rests on.
#[test]
fn the_label_changed_for_a_long_name_and_the_job_name_did_not() {
    let repo = long_repo();
    let legacy = legacy_label_value(RepositoryKind::ClusterRepository, &repo);
    let current = session_repo_label_value(RepositoryKind::ClusterRepository, &repo);
    assert_eq!(legacy.len(), 63);
    assert_ne!(legacy, current);
}

/// A session Job created by the previous client carries the OLD truncated
/// label. `session end` (CLI and console) must still find it and delete it;
/// before the fix the label-selected LIST came back empty and the caller
/// reported "nothing to end" while the session kept running.
#[tokio::test]
async fn a_session_with_the_legacy_label_is_found_and_stopped() {
    let repo = long_repo();
    let name = session_job_name(RepositoryKind::ClusterRepository, None, &repo);
    let mut labels = session_labels(RepositoryKind::ClusterRepository, &repo);
    labels.insert(
        SESSION_REPO_LABEL.to_string(),
        legacy_label_value(RepositoryKind::ClusterRepository, &repo),
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let ctx = apiserver_with(session_job(&name, &labels), log.clone());

    let job = find(&ctx, &repo)
        .await
        .expect("a session created by the previous client is found");
    assert_eq!(job.metadata.name.as_deref(), Some(name.as_str()));

    delete_session(&ctx, NS, &name).await.expect("stopped");
    let log = log.lock().unwrap();
    assert!(
        log.iter()
            .any(|l| *l == format!("DELETE /apis/batch/v1/namespaces/{NS}/jobs/{name}")),
        "the session Job is deleted: {log:?}"
    );
}

/// Reuse and join go through the same lookup: a second command against a
/// session the previous client started execs into it rather than trying to
/// create a Job that already exists.
#[tokio::test]
async fn a_session_with_the_legacy_label_is_reused() {
    let repo = long_repo();
    let name = session_job_name(RepositoryKind::ClusterRepository, None, &repo);
    let mut labels = session_labels(RepositoryKind::ClusterRepository, &repo);
    labels.insert(
        SESSION_REPO_LABEL.to_string(),
        legacy_label_value(RepositoryKind::ClusterRepository, &repo),
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let ctx = apiserver_with(session_job(&name, &labels), log.clone());
    let target = BrowseTarget {
        snapshot: "snap".into(),
        namespace: NS.into(),
        session_namespace: NS.into(),
        kopia_snapshot_id: "kdead".into(),
        repo: crate::testutil::s3_repo_handle(
            RepositoryKind::ClusterRepository,
            &repo,
            None,
            Some("kopiur"),
        ),
        ca_bundle_pem: None,
        projection: Default::default(),
    };
    let session = ExecSession::ensure(
        &ctx,
        &target,
        Duration::from_secs(60),
        &MoverImageSource::Fixed("mover".into()),
        &TracingProgress,
    )
    .await
    .expect("the running session is reused");
    assert_eq!(session.job_name, name);
    let log = log.lock().unwrap();
    assert!(
        log.iter().all(|l| l.starts_with("GET ")),
        "reusing a session creates and deletes nothing: {log:?}"
    );
}

#[tokio::test]
async fn a_session_with_the_current_label_is_found() {
    let repo = long_repo();
    let name = session_job_name(RepositoryKind::ClusterRepository, None, &repo);
    let labels = session_labels(RepositoryKind::ClusterRepository, &repo);
    let ctx = apiserver_with(session_job(&name, &labels), Arc::default());
    assert!(find(&ctx, &repo).await.is_some());
}

#[tokio::test]
async fn no_session_is_none_not_an_error() {
    let labels = session_labels(RepositoryKind::ClusterRepository, "other");
    let name = session_job_name(RepositoryKind::ClusterRepository, None, "other");
    let ctx = apiserver_with(session_job(&name, &labels), Arc::default());
    assert!(find(&ctx, &long_repo()).await.is_none());
}

/// The name is deterministic, so anything can hold it. A Job that is not a
/// browse session (no `session=browse` label) is never reported as one: `end`
/// deletes what this returns.
#[tokio::test]
async fn a_job_of_that_name_that_is_not_a_session_is_not_found() {
    let repo = long_repo();
    let name = session_job_name(RepositoryKind::ClusterRepository, None, &repo);
    let foreign = BTreeMap::from([("app".to_string(), "something-else".to_string())]);
    let ctx = apiserver_with(session_job(&name, &foreign), Arc::default());
    assert!(find(&ctx, &repo).await.is_none());
}
