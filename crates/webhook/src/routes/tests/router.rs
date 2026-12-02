use super::*;

#[tokio::test]
async fn undecodable_spec_is_denied() {
    // sources should be a list; give a string to force a decode error.
    let spec = json!({ "repository": { "name": "nas" }, "sources": "not-a-list" });
    let body = review_body("SnapshotPolicy", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("decode"), "msg was: {msg}");
}

#[tokio::test]
async fn review_without_request_is_invalid_deny() {
    let body = json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview"
    });
    let (status, v) = post_review(body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["response"]["allowed"], false);
}

#[tokio::test]
async fn healthz_ok() {
    let router = app(None);
    let resp = router
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}
