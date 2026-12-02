//! The tolerant-delete family (WI-12): [`delete_if_present`] (by name, 404 =
//! success, caller's propagation) and the UID-exact
//! [`crate::io::delete_exact`] / [`crate::io::delete_all_exact`] (404 and 409 =
//! success, background propagation, UID precondition).

use super::*;

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::client::Body;
use kube::core::ObjectMeta;
use serde_json::{Value, json};

use crate::io::{delete_all_exact, delete_exact};

/// One request as the mock saw it: method, path, decoded JSON body.
type Seen = (String, String, Value);

/// A client that records every request and answers it with `respond(method,
/// path)` → `(status, body)`.
fn scripted_client(
    log: Arc<Mutex<Vec<Seen>>>,
    respond: fn(&str, &str) -> (u16, Value),
) -> kube::Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let (code, resp) = respond(&method, &path);
            log.lock().expect("log").push((method, path, body));
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::from_u16(code).expect("status"))
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&resp).expect("json")))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "default")
}

fn status(code: u16) -> (u16, Value) {
    (
        code,
        json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "code": code}),
    )
}

fn deleted() -> (u16, Value) {
    (
        200,
        json!({"kind": "Status", "apiVersion": "v1", "status": "Success"}),
    )
}

fn cm_api(log: &Arc<Mutex<Vec<Seen>>>, respond: fn(&str, &str) -> (u16, Value)) -> Api<ConfigMap> {
    Api::namespaced(scripted_client(log.clone(), respond), "ns")
}

fn meta(name: Option<&str>, uid: &str) -> ObjectMeta {
    ObjectMeta {
        name: name.map(str::to_string),
        namespace: Some("ns".into()),
        uid: Some(uid.into()),
        ..Default::default()
    }
}

// --- delete_if_present ----------------------------------------------------

#[tokio::test]
async fn delete_if_present_treats_404_as_success_and_nothing_else() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let dp = DeleteParams::default();
    delete_if_present(&cm_api(&log, |_, _| deleted()), "c", &dp)
        .await
        .expect("200 is success");
    delete_if_present(&cm_api(&log, |_, _| status(404)), "c", &dp)
        .await
        .expect("404 is success: the object is gone");
    // Only 404 is tolerated by name: a 409/500 propagates.
    for code in [409, 500] {
        let api = match code {
            409 => cm_api(&log, |_, _| status(409)),
            _ => cm_api(&log, |_, _| status(500)),
        };
        let err = delete_if_present(&api, "c", &dp).await.unwrap_err();
        assert!(
            matches!(err, Error::Kube(kube::Error::Api(ref e)) if e.code == code),
            "{err:?}"
        );
    }
    let seen = log.lock().unwrap();
    assert!(
        seen.iter()
            .all(|(m, p, _)| m == "DELETE" && p == "/api/v1/namespaces/ns/configmaps/c")
    );
}

#[tokio::test]
async fn delete_if_present_sends_the_callers_propagation() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let api = cm_api(&log, |_, _| deleted());
    delete_if_present(&api, "c", &DeleteParams::background())
        .await
        .unwrap();
    delete_if_present(&api, "c", &DeleteParams::default())
        .await
        .unwrap();
    let seen = log.lock().unwrap();
    assert_eq!(seen[0].2["propagationPolicy"], "Background");
    assert!(
        seen[1].2.get("propagationPolicy").is_none(),
        "{:?}",
        seen[1].2
    );
}

// --- delete_exact / delete_all_exact --------------------------------------

#[tokio::test]
async fn delete_exact_sends_the_uid_precondition_and_tolerates_404_and_409() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let m = meta(Some("c"), "uid-1");
    delete_exact(&cm_api(&log, |_, _| status(404)), &m)
        .await
        .expect("404 = gone");
    delete_exact(&cm_api(&log, |_, _| status(409)), &m)
        .await
        .expect("409 = replaced under the same name: ours is gone");
    let err = delete_exact(&cm_api(&log, |_, _| status(500)), &m)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Kube(kube::Error::Api(ref e)) if e.code == 500),
        "{err:?}"
    );

    let seen = log.lock().unwrap();
    assert_eq!(seen.len(), 3);
    for (method, path, body) in seen.iter() {
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/api/v1/namespaces/ns/configmaps/c");
        assert_eq!(body["preconditions"]["uid"], "uid-1");
        assert_eq!(body["propagationPolicy"], "Background");
    }
}

#[tokio::test]
async fn delete_exact_of_a_nameless_object_is_a_no_op() {
    let log = Arc::new(Mutex::new(Vec::new()));
    delete_exact(&cm_api(&log, |_, _| status(500)), &meta(None, "u"))
        .await
        .expect("nothing to address, nothing to do");
    assert!(log.lock().unwrap().is_empty());
}

fn two_listed(method: &str, path: &str) -> (u16, Value) {
    match (method, path.rsplit('/').next()) {
        ("GET", _) => (
            200,
            json!({"apiVersion": "v1", "kind": "ConfigMapList", "metadata": {}, "items": [
                {"metadata": {"name": "a", "namespace": "ns", "uid": "uid-a"}},
                {"metadata": {"name": "b", "namespace": "ns", "uid": "uid-b"}},
            ]}),
        ),
        (_, Some("a")) => status(404),
        (_, _) => status(409),
    }
}

#[tokio::test]
async fn delete_all_exact_deletes_each_listed_object_by_its_own_uid() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let params = kube::api::ListParams::default().labels("owner=x");
    delete_all_exact(&cm_api(&log, two_listed), &params)
        .await
        .expect("404 and 409 are both success");
    let seen = log.lock().unwrap();
    let deletes: Vec<_> = seen
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, b)| (p.as_str(), b["preconditions"]["uid"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(
        deletes,
        [
            ("/api/v1/namespaces/ns/configmaps/a", "uid-a"),
            ("/api/v1/namespaces/ns/configmaps/b", "uid-b"),
        ]
    );
}

#[tokio::test]
async fn delete_all_exact_stops_on_the_first_real_error() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let respond = |method: &str, _: &str| match method {
        "GET" => two_listed("GET", ""),
        _ => status(500),
    };
    let err = delete_all_exact(&cm_api(&log, respond), &Default::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Kube(kube::Error::Api(ref e)) if e.code == 500),
        "{err:?}"
    );
    let deletes = log
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .count();
    assert_eq!(
        deletes, 1,
        "the sweep must not plough on past a non-404/409 error"
    );
}
