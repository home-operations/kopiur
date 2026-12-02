use super::*;

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};

use k8s_openapi::jiff::SignedDuration;

use kube::client::Body;

/// One recorded API call: method + a JSON view of the body (empty for GET).
type Recorded = (String, serde_json::Value);

/// A kube `Client` whose responses are canned per (method) and whose
/// requests are recorded for assertion. `responses` maps the HTTP
/// method to (status, body-JSON).
fn mock_client(
    responses: Vec<(&'static str, StatusCode, serde_json::Value)>,
    log: Arc<Mutex<Vec<Recorded>>>,
) -> Client {
    let responses = Arc::new(responses);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let responses = responses.clone();
        let log = log.clone();
        async move {
            let method = req.method().as_str().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("collect request body")
                .to_bytes();
            let body_json: serde_json::Value =
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            log.lock().unwrap().push((method.clone(), body_json));
            let (_, status, body) = responses
                .iter()
                .find(|(m, _, _)| *m == method)
                .unwrap_or_else(|| panic!("unexpected {method} request in mock"));
            let resp = Response::builder()
                .status(*status)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(body).unwrap()))
                .unwrap();
            Ok::<_, std::convert::Infallible>(resp)
        }
    });
    Client::new(svc, "test-ns")
}

fn lease_json(holder: &str, renewed_secs_ago: i64, transitions: i32) -> serde_json::Value {
    let renew = Timestamp::now() - SignedDuration::from_secs(renewed_secs_ago);
    serde_json::json!({
        "apiVersion": "coordination.k8s.io/v1",
        "kind": "Lease",
        "metadata": { "name": "kopiur-leader", "namespace": "test-ns",
                      "resourceVersion": "42" },
        "spec": {
            "holderIdentity": holder,
            "leaseDurationSeconds": 15,
            // Serialize through MicroTime so the wire format is exactly
            // what the real API server emits (and kube parses).
            "renewTime": serde_json::to_value(MicroTime(renew)).unwrap(),
            "leaseTransitions": transitions,
        }
    })
}

fn status_json(code: u16, reason: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "message": reason, "reason": reason, "code": code
    })
}

fn election_cfg() -> LeaderElection {
    LeaderElection {
        lease_name: "kopiur-leader".to_string(),
        namespace: "test-ns".to_string(),
        timings: LeaseTimings::default(),
    }
}

/// A client whose responses never arrive — a connected-but-stalled
/// apiserver (the OOM-flap signature), as opposed to one that refuses.
fn hanging_client() -> Client {
    let svc = tower::service_fn(move |_req: Request<Body>| async move {
        std::future::pending::<()>().await;
        unreachable!("the hanging mock never responds");
        #[allow(unreachable_code)]
        Ok::<Response<Body>, std::convert::Infallible>(
            Response::builder().body(Body::empty()).unwrap(),
        )
    });
    Client::new(svc, "test-ns")
}

mod claim;
mod reconfirm;
mod release;
mod renewal;
