//! Dev-only test fixtures shared by the kopiur crates' unit tests.
//!
//! Every builder here returns a hermetic [`kube::Client`] backed by a
//! `tower::service_fn` mock — no cluster, no network. These used to be copied
//! verbatim into a dozen test modules across `kopiur-controller`,
//! `kopiur-mover` and `kopiur-webhook`; this crate is their single home.
//!
//! It cannot live in `kopiur-api`'s `testutil`: that crate must stay free of
//! `kube::Client` (see `CLAUDE.md`), and these mocks are nothing but clients.

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use kube::Client;
use kube::client::Body;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

/// The request log a [`logging_client`] appends one line to per request.
pub type RequestLog = Arc<Mutex<Vec<String>>>;

/// How a [`logging_client`] renders each request into its [`RequestLog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// `"/apis/…/name"` — the URI path only.
    Path,
    /// `"GET /apis/…/name"` — the HTTP method, a space, then the URI path.
    MethodPath,
}

impl LogFormat {
    fn render(self, req: &Request<Body>) -> String {
        match self {
            Self::Path => req.uri().path().to_string(),
            Self::MethodPath => format!("{} {}", req.method(), req.uri().path()),
        }
    }
}

/// A JSON response with `status` and `body`, as the apiserver sends one.
fn json_response(status: StatusCode, body: &Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(body).expect("a serde_json::Value always serializes"),
        ))
        .expect("a status + one header + a body is a valid response")
}

/// A client that appends every request (rendered per `format`) to `log` and
/// answers each one with `status` + `body`. `default_ns` is the client's
/// default namespace.
pub fn logging_client(
    log: RequestLog,
    status: StatusCode,
    body: Value,
    default_ns: &str,
    format: LogFormat,
) -> Client {
    let body = Arc::new(body);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let body = body.clone();
        async move {
            log.lock()
                .expect("request log mutex poisoned")
                .push(format.render(&req));
            Ok::<_, std::convert::Infallible>(json_response(status, &body))
        }
    });
    Client::new(svc, default_ns)
}

/// A client whose every request returns `200 OK` with the same `body` — a
/// stand-in for a single `Api::get`/`Api::list` the code under test makes.
pub fn json_client(body: Value, default_ns: &str) -> Client {
    let svc = tower::service_fn(move |_req: Request<Body>| {
        let resp = json_response(StatusCode::OK, &body);
        async move { Ok::<_, std::convert::Infallible>(resp) }
    });
    Client::new(svc, default_ns)
}

/// A client that routes by URI-path substring: the first route whose fragment
/// the request path contains wins (`200 OK` + its body); any unmatched path
/// gets an empty list body `{"items": []}`.
pub fn path_client(routes: Vec<(&'static str, Value)>, default_ns: &str) -> Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let path = req.uri().path();
        let body = routes
            .iter()
            .find(|(fragment, _)| path.contains(fragment))
            .map(|(_, b)| b.clone())
            .unwrap_or_else(|| json!({ "items": [] }));
        let resp = json_response(StatusCode::OK, &body);
        async move { Ok::<_, std::convert::Infallible>(resp) }
    });
    Client::new(svc, default_ns)
}

/// A client that answers EVERY request with HTTP `code` and a Kubernetes
/// `Status` body carrying `reason` (message `"<path> <reason>"`), the way the
/// apiserver answers a GET of an absent object (404) or an RBAC/apiserver
/// fault (403/500).
pub fn status_client(code: u16, reason: &'static str, default_ns: &str) -> Client {
    let status =
        StatusCode::from_u16(code).expect("status_client: code must be a valid HTTP status");
    let svc = tower::service_fn(move |req: Request<Body>| {
        let body = json!({
            "apiVersion": "v1",
            "kind": "Status",
            "status": "Failure",
            "message": format!("{} {reason}", req.uri().path()),
            "reason": reason,
            "code": code,
        });
        let resp = json_response(status, &body);
        async move { Ok::<_, std::convert::Infallible>(resp) }
    });
    Client::new(svc, default_ns)
}

/// The `Status` body the apiserver returns for a GET of an absent object.
pub fn not_found_body() -> Value {
    json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": "NotFound", "code": 404,
    })
}

/// A `kube::Error::Api` with `code`, `reason` and `message`, as the client
/// surfaces an apiserver failure.
pub fn api_error(code: u16, reason: &str, message: &str) -> kube::Error {
    kube::Error::Api(
        kube::core::Status::failure(message, reason)
            .with_code(code)
            .boxed(),
    )
}
