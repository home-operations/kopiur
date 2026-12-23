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

mod stalled;
#[cfg(test)]
mod tests;

pub use stalled::{StalledJobList, stalled_job_list_client};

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

/// One request a [`routed_client`] received, decoded for its router.
#[derive(Debug, Clone, PartialEq)]
pub struct SeenRequest {
    /// The HTTP method, e.g. `"GET"`.
    pub method: String,
    /// The URI path.
    pub path: String,
    /// The URI query, `""` when there is none.
    pub query: String,
    /// The JSON request body; `Null` when the body is empty or not JSON.
    pub body: Value,
}

impl SeenRequest {
    /// The query string's parameters, percent-decoded, in order. A label
    /// selector arrives as `labelSelector=a%2Fb%3Dc%2Cd%3De`; this is
    /// `("labelSelector", "a/b=c,d=e")`.
    pub fn query_params(&self) -> Vec<(String, String)> {
        query_params(&self.query)
    }

    /// The decoded value of the first query parameter named `key`.
    pub fn query_param(&self, key: &str) -> Option<String> {
        self.query_params()
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
}

/// Split a URI query into percent-decoded `(key, value)` pairs, in order.
/// Empty segments (a leading or doubled `&`) are skipped; a key with no `=`
/// has an empty value.
pub fn query_params(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

/// Decode `%XX` escapes and `+` (a space, in a query). A malformed escape is
/// kept as written: this is for assertions, and a wrong guess would hide it.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| raw.get(i + 1..i + 3))
            .flatten()
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (bytes[i], hex) {
            (_, Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (b'+', None) => {
                out.push(b' ');
                i += 1;
            }
            (other, None) => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A client that decodes every request into a [`SeenRequest`] and answers it
/// with the status and JSON body `route` returns. The router is where a test
/// records what it saw and picks a reply per method/path; `default_ns` is the
/// client's default namespace.
pub fn routed_client<F>(default_ns: &str, route: F) -> Client
where
    F: Fn(&SeenRequest) -> (StatusCode, Value) + Send + Sync + 'static,
{
    let route = Arc::new(route);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let route = Arc::clone(&route);
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let query = req.uri().query().unwrap_or_default().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("a mock request body is readable")
                .to_bytes();
            let seen = SeenRequest {
                method,
                path,
                query,
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            };
            let (status, body) = route(&seen);
            Ok::<_, std::convert::Infallible>(json_response(status, &body))
        }
    });
    Client::new(svc, default_ns)
}

/// A `batch/v1` `JobList` body carrying `items`, as a Job LIST answers.
pub fn job_list_body<T: serde::Serialize>(items: &[T]) -> Value {
    json!({ "apiVersion": "batch/v1", "kind": "JobList", "metadata": {}, "items": items })
}

/// Assert every value of `labels` fits the 63-character Kubernetes label-value
/// limit, naming the offending label when one does not.
pub fn assert_label_values_fit(labels: &std::collections::BTreeMap<String, String>) {
    for (k, v) in labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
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

/// A Kubernetes `Status` failure body with `code`, `reason` and `message`, as
/// the apiserver answers a refused request.
pub fn status_body(code: u16, reason: &str, message: &str) -> Value {
    json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": reason, "code": code, "message": message,
    })
}

/// The `422 Invalid` body the apiserver returns when FIELD validation fails:
/// `details.causes` lists one `FieldValueInvalid` per entry of `fields`. With
/// no fields it is the cause-less `422 Invalid` an admission policy
/// (ValidatingAdmissionPolicy) denial produces.
pub fn invalid_body(message: &str, fields: &[&str]) -> Value {
    let mut body = status_body(422, "Invalid", message);
    if !fields.is_empty() {
        let causes: Vec<Value> = fields
            .iter()
            .map(|field| {
                json!({
                    "reason": "FieldValueInvalid",
                    "message": format!("Invalid value: {message}"),
                    "field": field,
                })
            })
            .collect();
        body["details"] = json!({ "causes": causes });
    }
    body
}

/// [`invalid_body`] as the `kube::Error::Api` the client surfaces.
pub fn invalid_error(message: &str, fields: &[&str]) -> kube::Error {
    kube::Error::Api(Box::new(
        serde_json::from_value(invalid_body(message, fields))
            .expect("a Status body deserializes into kube's Status"),
    ))
}
