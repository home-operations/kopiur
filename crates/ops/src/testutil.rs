//! Test-only helpers shared by this crate's unit tests.

use std::sync::{Arc, Mutex};

use http::{Method, StatusCode};
use kube::Client;

use kopiur_api::backend::{Backend, S3Backend};
use kopiur_api::common::{Encryption, RepositoryKind, SecretKeyRef};
use kopiur_api::repository::RepositoryRoute;

use crate::browse::resolve::RepoHandle;

/// The requests a [`mock_client`] received, as `METHOD /path?query`.
pub(crate) type RequestLog = Arc<Mutex<Vec<String>>>;

/// A kube `Client` that answers every request from `respond(method, path)`,
/// recording each one in `log`. No network: a thin adapter over the
/// workspace's shared [`kopiur_testkit::routed_client`].
pub(crate) fn mock_client<F>(log: RequestLog, respond: F) -> Client
where
    F: Fn(&Method, &str) -> (StatusCode, serde_json::Value) + Send + Sync + 'static,
{
    kopiur_testkit::routed_client("test-ns", move |req| {
        let line = match req.query.as_str() {
            "" => format!("{} {}", req.method, req.path),
            query => format!("{} {}?{query}", req.method, req.path),
        };
        log.lock().expect("request log").push(line);
        let method: Method = req.method.parse().expect("an HTTP method");
        respond(&method, &req.path)
    })
}

/// The `Status` body the apiserver sends with a 403.
pub(crate) fn forbidden_status(message: &str) -> (StatusCode, serde_json::Value) {
    (
        StatusCode::FORBIDDEN,
        serde_json::json!({
            "kind": "Status",
            "apiVersion": "v1",
            "metadata": {},
            "status": "Failure",
            "message": message,
            "reason": "Forbidden",
            "code": 403,
        }),
    )
}

/// An in-namespace S3 repository `name` of `kind` (living in `ns`; `None` for
/// a `ClusterRepository`) whose password Secret `creds` is pinned to
/// `secret_ns`: the browse tests' repository.
pub(crate) fn s3_repo_handle(
    kind: RepositoryKind,
    name: &str,
    ns: Option<&str>,
    secret_ns: Option<&str>,
) -> RepoHandle {
    let backend = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: None,
        tls: None,
    });
    let encryption = Encryption {
        password_secret_ref: SecretKeyRef {
            name: "creds".into(),
            key: Some("KOPIA_PASSWORD".into()),
            namespace: secret_ns.map(str::to_string),
        },
    };
    RepoHandle {
        kind,
        name: name.into(),
        uid: "u1".into(),
        namespace: ns.map(str::to_string),
        execution: kopiur_api::ExecutionMode::InNamespace,
        route: RepositoryRoute::resolve(backend.split(), Some(&encryption)).expect("direct"),
        backend,
        mode: Default::default(),
        mover_defaults: None,
    }
}
