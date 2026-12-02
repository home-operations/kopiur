use super::*;

#[tokio::test]
async fn router_echoes_uid_and_allows_valid_backup_config() {
    let body = review_body(
        "SnapshotPolicy",
        "billing",
        "uid-123",
        good_backup_config_spec(),
    );
    let (status, v) = post_review(body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["response"]["uid"], "uid-123");
    assert_eq!(v["response"]["allowed"], true);
}

#[tokio::test]
async fn cluster_repo_ref_with_namespace_is_denied() {
    let spec = json!({
        "repository": { "kind": "ClusterRepository", "name": "shared", "namespace": "nope" },
        "sources": [ { "pvc": { "name": "data" } } ]
    });
    let body = review_body("SnapshotPolicy", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("ClusterRepository"), "msg was: {msg}");
}

#[tokio::test]
async fn cluster_repo_ref_without_client_fails_closed() {
    // Valid ref shape, but kind=ClusterRepository with no client => fail closed.
    let spec = json!({
        "repository": { "kind": "ClusterRepository", "name": "shared" },
        "sources": [ { "pvc": { "name": "data" } } ]
    });
    let body = review_body("SnapshotPolicy", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("denying"), "msg was: {msg}");
}

#[tokio::test]
async fn backup_config_with_no_sources_is_denied() {
    let spec = json!({
        "repository": { "kind": "Repository", "name": "nas" },
        "sources": []
    });
    let body = review_body("SnapshotPolicy", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
}

#[tokio::test]
async fn backup_schedule_bad_cron_denied() {
    let spec = json!({
        "policyRef": { "name": "c" },
        "schedule": { "cron": "totally bad" }
    });
    let body = review_body("SnapshotSchedule", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("cron"), "msg was: {msg}");
}

#[tokio::test]
async fn backup_schedule_emits_no_spec_mutating_default_patch() {
    // ADR-0005 §1/§14(d): runOnCreate (false) and concurrencyPolicy (Forbid) now
    // carry real OpenAPI defaults in the CRD schema, so the webhook NO LONGER
    // patches them into spec (the status-only-write invariant). The schedule is
    // allowed and the webhook emits no spec-mutating patch.
    let spec = json!({
        "policyRef": { "name": "c" },
        "schedule": { "cron": "0 2 * * *" }
    });
    let body = review_body("SnapshotSchedule", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
    // No patch at all is expected; if one is present it must not touch spec.
    if v["response"]["patch"].is_array() {
        let patch = decode_patch(&v);
        let touches_spec = patch
            .iter()
            .any(|op| op["path"].as_str().is_some_and(|p| p.starts_with("/spec")));
        assert!(
            !touches_spec,
            "the webhook must not mutate SnapshotSchedule spec (defaults are OpenAPI): {patch:?}"
        );
    }
}
