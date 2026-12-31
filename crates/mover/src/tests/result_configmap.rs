//! Reading an earlier attempt's result: "there is none" and "it could not be read" must
//! not be mixed up, because the next write replaces it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::flow::result_configmap::read_result;
use http::{Request, Response};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::client::Body;
use serde_json::{Value, json};

/// An API server that gives these answers in order, repeating the last one.
fn api(answers: Vec<(u16, Value)>) -> (kube::Api<ConfigMap>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let service = tower::service_fn(move |_: Request<Body>| {
        let call = seen.fetch_add(1, Ordering::SeqCst);
        let (status, body) = answers[call.min(answers.len() - 1)].clone();
        async move {
            let body = Body::from(serde_json::to_vec(&body).unwrap());
            Ok::<_, std::convert::Infallible>(
                Response::builder().status(status).body(body).unwrap(),
            )
        }
    });
    let client = kube::Client::new(service, "ns");
    (kube::Api::namespaced(client, "ns"), calls)
}

fn status(code: u16) -> (u16, Value) {
    let reason = if code == 404 {
        "NotFound"
    } else {
        "InternalError"
    };
    let body = json!({ "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "message": "", "reason": reason, "code": code });
    (code, body)
}

fn config_map(data: Value) -> (u16, Value) {
    (200, json!({ "metadata": { "name": "r" }, "data": data }))
}

async fn read(answers: Vec<(u16, Value)>) -> (Result<Option<Vec<u8>>>, usize) {
    let (api, calls) = api(answers);
    let read = read_result(&api, "r", "ns", &[Duration::ZERO; 3]).await;
    (read, calls.load(Ordering::SeqCst))
}

#[tokio::test]
async fn only_a_result_that_is_not_there_reads_as_none() {
    for absent in [
        status(404),
        config_map(Value::Null),
        config_map(json!({ "other": "x" })),
    ] {
        let (result, calls) = read(vec![absent]).await;
        assert_eq!((result.unwrap(), calls), (None, 1));
    }
}

#[tokio::test]
async fn a_blip_is_retried_and_an_outage_is_an_error() {
    let stored = || config_map(json!({ "result.json": "[1,2]" }));
    let (result, calls) = read(vec![status(500), status(500), stored()]).await;
    assert_eq!((result.unwrap(), calls), (Some(vec![1, 2]), 3));

    let (result, calls) = read(vec![status(500)]).await;
    let message = result.unwrap_err().to_string();
    assert!(message.contains("nothing was deleted"), "{message}");
    assert_eq!(kopiur_api::message_shape_issue(&message), None, "{message}");
    assert_eq!(calls, 4);

    let (result, _) = read(vec![config_map(json!({ "result.json": "{" }))]).await;
    result.expect_err("something is there, but not a result");
}
