use super::*;

// --- C2/C6: verify live before destruction/creation ---------------------

#[test]
fn live_row_actionable_truth_table() {
    assert!(!live_row_actionable(None), "gone: skip");
    let live = snapshot_row("team-a", "row", &[]);
    assert!(live_row_actionable(Some(&live)));
    let mut terminating = snapshot_row("team-a", "row", &[]);
    terminating.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    assert!(
        !live_row_actionable(Some(&terminating)),
        "terminating: skip"
    );
}

#[tokio::test]
async fn confirm_row_live_verifies_with_one_get_and_skips_absent() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "team-a");

    assert!(!confirm_row_live(&api, "gone").await.unwrap());
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "the C2/C6 guard is exactly one live GET"
    );
}

#[tokio::test]
async fn confirm_row_live_skips_a_terminating_row() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let body = serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": {
            "name": "draining", "namespace": "team-a",
            "deletionTimestamp": "2026-01-01T00:00:00Z",
            "finalizers": ["kopiur.home-operations.com/snapshot"],
        },
        "spec": {},
    });
    let client = logging_client(log.clone(), StatusCode::OK, body);
    let ctx = Context::test_context(client);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "team-a");

    assert!(!confirm_row_live(&api, "draining").await.unwrap());
}

#[tokio::test]
async fn confirm_row_live_passes_a_live_row() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let body = serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": "alive", "namespace": "team-a" },
        "spec": {},
    });
    let client = logging_client(log.clone(), StatusCode::OK, body);
    let ctx = Context::test_context(client);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "team-a");

    assert!(confirm_row_live(&api, "alive").await.unwrap());
}
