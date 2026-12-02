//! Shared fixtures for the repository-lifecycle tests: one object per kind,
//! a request-recording mock apiserver, and a `Context` over it. The shared
//! lifecycle is generic over `RepoObject`, so every behavioural test runs
//! against BOTH kinds through these.

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use kube::client::Body;
use serde_json::{Value, json};

use kopiur_api::{ClusterRepository, Repository};

/// A namespaced `Repository` `nas` in `billing` with the given extra `spec`
/// and `status`, parsed from JSON the way the apiserver hands it over.
pub(crate) fn namespaced(spec_extra: Value, status: Value) -> Repository {
    let mut spec = json!({
        "backend": { "filesystem": { "path": "/repo" } },
        "encryption": { "passwordSecretRef": { "name": "pw" } }
    });
    merge(&mut spec, spec_extra);
    serde_json::from_value(json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "billing", "uid": "uid-nas", "generation": 3 },
        "spec": spec,
        "status": status,
    }))
    .expect("a valid Repository")
}

/// A `ClusterRepository` `shared` whose credential Secret lives in
/// `kopia-system`, with the given extra `spec` and `status`.
pub(crate) fn cluster(spec_extra: Value, status: Value) -> ClusterRepository {
    let mut spec = json!({
        "backend": { "filesystem": { "path": "/repo" } },
        "encryption": { "passwordSecretRef": { "name": "pw", "namespace": "kopia-system" } },
        "allowedNamespaces": { "list": ["a", "b"] }
    });
    merge(&mut spec, spec_extra);
    serde_json::from_value(json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": "shared", "uid": "uid-shared", "generation": 3 },
        "spec": spec,
        "status": status,
    }))
    .expect("a valid ClusterRepository")
}

fn merge(base: &mut Value, extra: Value) {
    if let (Some(b), Value::Object(e)) = (base.as_object_mut(), extra) {
        b.extend(e);
    }
}

/// One request the mock apiserver saw: `"METHOD /path"` plus the body.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub line: String,
    pub body: Value,
}

/// The shared request log of a [`recording_client`].
pub(crate) type Log = Arc<Mutex<Vec<Seen>>>;

/// A mock apiserver that records every request and answers it with
/// `respond(method, path)` → `(status, body)`.
pub(crate) fn recording_client(
    log: Log,
    respond: impl Fn(&str, &str) -> (StatusCode, Value) + Send + Sync + 'static,
) -> kube::Client {
    let respond = Arc::new(respond);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let respond = respond.clone();
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            log.lock().expect("log").push(Seen {
                line: format!("{method} {path}"),
                body,
            });
            let (status, out) = respond(&method, &path);
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&out).expect("json")))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "default")
}

/// The `Status` body the apiserver returns for an absent object.
pub(crate) fn not_found() -> (StatusCode, Value) {
    (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body())
}

/// The recorded request lines.
pub(crate) fn lines(log: &Log) -> Vec<String> {
    log.lock()
        .expect("log")
        .iter()
        .map(|s| s.line.clone())
        .collect()
}
