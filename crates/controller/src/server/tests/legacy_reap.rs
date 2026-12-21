//! #887: a 55-63-char instance's objects left under their pre-#887 names are
//! reaped through a mocked apiserver — only the ones this repository owns.

use super::*;
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<String>>>;

/// GET of the legacy Deployment answers one owned by `uid-repo`; GET of the
/// legacy ConfigMap answers a FOREIGN one; every other GET is a 404; DELETE
/// succeeds. Logs `METHOD path` per request.
fn mock(log: Log, legacy: String) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let (log, legacy) = (log.clone(), legacy.clone());
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            log.lock().expect("log").push(format!("{method} {path}"));
            let meta = |owner: &str| {
                serde_json::json!({
                    "name": legacy, "namespace": "apps", "uid": format!("obj-{owner}"),
                    "ownerReferences": [{ "apiVersion": "kopiur.home-operations.com/v1alpha1",
                        "kind": "Repository", "name": "r", "uid": owner }],
                })
            };
            let (status, body) = match method.as_str() {
                "GET" if path.ends_with(&format!("/deployments/{legacy}")) => (
                    StatusCode::OK,
                    serde_json::json!({ "apiVersion": "apps/v1", "kind": "Deployment",
                        "metadata": meta("uid-repo") }),
                ),
                "GET" if path.ends_with(&format!("/configmaps/{legacy}")) => (
                    StatusCode::OK,
                    serde_json::json!({ "apiVersion": "v1", "kind": "ConfigMap",
                        "metadata": meta("uid-someone-else") }),
                ),
                "DELETE" => (
                    StatusCode::OK,
                    serde_json::json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }),
                ),
                _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).expect("json")))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "apps")
}

#[tokio::test]
async fn only_this_repositorys_legacy_objects_are_deleted() {
    let instance = "i".repeat(60);
    let legacy = format!("{instance}-kopia-ui");
    let log: Log = Arc::default();
    reap_legacy_server_objects(
        &mock(log.clone(), legacy.clone()),
        "apps",
        &instance,
        "uid-repo",
    )
    .await;
    let deletes: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.starts_with("DELETE"))
        .cloned()
        .collect();
    assert_eq!(
        deletes,
        vec![format!(
            "DELETE /apis/apps/v1/namespaces/apps/deployments/{legacy}"
        )],
        "the owned Deployment only — never the foreign ConfigMap"
    );
}

#[tokio::test]
async fn an_instance_whose_names_did_not_change_costs_no_request() {
    let log: Log = Arc::default();
    reap_legacy_server_objects(&mock(log.clone(), String::new()), "apps", "nas", "uid-repo").await;
    reap_legacy_server_objects(
        &mock(log.clone(), String::new()),
        "apps",
        &"i".repeat(64),
        "uid-repo",
    )
    .await;
    assert!(log.lock().unwrap().is_empty());
}
