//! Test-only helpers shared by this crate's unit tests.

use std::sync::{Arc, Mutex};

use http::{Method, Request, Response, StatusCode};
use kube::Client;
use kube::client::Body;

/// The requests a [`mock_client`] received, as `METHOD /path?query`.
pub(crate) type RequestLog = Arc<Mutex<Vec<String>>>;

/// A kube `Client` that answers every request from `respond(method, path)`,
/// recording each one in `log`. No network: the repo's `tower::service_fn`
/// pattern.
pub(crate) fn mock_client<F>(log: RequestLog, respond: F) -> Client
where
    F: Fn(&Method, &str) -> (StatusCode, serde_json::Value) + Clone + Send + Sync + 'static,
{
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let respond = respond.clone();
        async move {
            let uri = req.uri();
            let line = match uri.query() {
                Some(query) => format!("{} {}?{query}", req.method(), uri.path()),
                None => format!("{} {}", req.method(), uri.path()),
            };
            log.lock().expect("request log").push(line);
            let (status, body) = respond(req.method(), uri.path());
            let response = Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string().into_bytes()))
                .expect("a mock response builds");
            Ok::<_, std::convert::Infallible>(response)
        }
    });
    Client::new(svc, "test-ns")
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
