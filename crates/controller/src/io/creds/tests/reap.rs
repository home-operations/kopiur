use super::*;

// --- shrink_walk_is_vacuous: skip the trailing-copy probe when no
// trailing index can exist (#382 M2b) ------------------------------------
#[test]
fn shrink_walk_vacuous_only_past_the_max_index() {
    // 0 or 1 live refs: index 1 (or 0) may hold a stale trailing copy —
    // the walk must run.
    assert!(!shrink_walk_is_vacuous(0));
    assert!(!shrink_walk_is_vacuous(1));
    // The full set (password + backend auth) covers every index the
    // projector ever writes — nothing past it can exist, skip the probe.
    assert!(shrink_walk_is_vacuous(MAX_CREDS_IDX + 1));
    assert!(shrink_walk_is_vacuous(MAX_CREDS_IDX + 2));
}

// --- reap pre-check is a METADATA read (#382 M2b): the reapability
// decision + precondition pin need only metadata, so the request must
// carry the PartialObjectMetadata Accept header (the Secret payload stays
// off the wire). -----------------------------------------------------------
mod reap_metadata_wire {
    use super::*;
    use std::sync::{Arc, Mutex};

    use http::{Request, Response, StatusCode};
    use kube::Client;
    use kube::client::Body;

    /// Records each request's `Accept` header; answers everything 404.
    fn accept_logging_client(log: Arc<Mutex<Vec<String>>>) -> Client {
        let svc = tower::service_fn(move |req: Request<Body>| {
            let log = log.clone();
            async move {
                let accept = req
                    .headers()
                    .get(http::header::ACCEPT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                log.lock().unwrap().push(accept);
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            serde_json::to_vec(&serde_json::json!({
                                "kind": "Status", "apiVersion": "v1",
                                "status": "Failure", "reason": "NotFound",
                                "code": 404,
                            }))
                            .unwrap(),
                        ))
                        .unwrap(),
                )
            }
        });
        Client::new(svc, "team-a")
    }

    #[tokio::test]
    async fn reap_precheck_requests_partial_object_metadata() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let api: Api<Secret> = Api::namespaced(accept_logging_client(log.clone()), "team-a");
        let signal = reap_projected_copy(&api, "app-creds-0", "uid-123")
            .await
            .expect("404 pre-check is the benign Absent outcome");
        assert!(matches!(signal, ReapSignal::Absent));
        let accepts = log.lock().unwrap();
        assert_eq!(accepts.len(), 1);
        assert!(
            accepts[0].contains("as=PartialObjectMetadata"),
            "the pre-check must be a metadata-only GET, sent Accept: {}",
            accepts[0]
        );
    }
}
