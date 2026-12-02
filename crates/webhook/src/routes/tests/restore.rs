use super::*;

#[tokio::test]
async fn restore_identity_without_repository_denied() {
    let spec = json!({
        "source": { "identity": { "username": "u", "hostname": "h" } },
        "target": { "pvcRef": { "name": "tgt" } }
    });
    let body = review_body("Restore", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("repository"), "msg was: {msg}");
}

#[tokio::test]
async fn restore_backup_ref_allowed() {
    let spec = json!({
        "source": { "snapshotRef": { "name": "b" } },
        "target": { "pvcRef": { "name": "tgt" } }
    });
    let body = review_body("Restore", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
}

#[tokio::test]
async fn restore_without_target_is_denied() {
    // ADR-0005 §9: a Restore with no `target` is invalid — the decode fails and
    // the webhook denies with an actionable message.
    let spec = json!({ "source": { "snapshotRef": { "name": "b" } } });
    let body = review_body("Restore", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("target"), "msg was: {msg}");
}

#[tokio::test]
async fn restore_populator_allowed() {
    // ADR-0005 §9: explicit passive-populator mode.
    let spec = json!({
        "source": { "fromPolicy": { "name": "pg" } },
        "target": { "populator": {} }
    });
    let body = review_body("Restore", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
}

#[tokio::test]
async fn restore_populator_with_inherit_security_context_is_denied() {
    // ADR-0005 §9: no workload pod exists at provision time for a populator, so
    // inheritSecurityContextFrom is rejected.
    let spec = json!({
        "source": { "fromPolicy": { "name": "pg" } },
        "target": { "populator": {} },
        "mover": { "inheritSecurityContextFrom": { "workloadSelector": { "podSelector": { "matchLabels": { "app": "pg" } } } } }
    });
    let body = review_body("Restore", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(
        msg.contains("inheritSecurityContextFrom") && msg.contains("populator"),
        "msg was: {msg}"
    );
}

#[tokio::test]
async fn restore_pvc_consumer_inherit_is_denied_as_backup_only() {
    // pvcConsumer derives from a backup SOURCE PVC; a restore has none → rejected.
    let spec = json!({
        "source": { "snapshotRef": { "name": "snap-1" } },
        "target": { "pvcRef": { "name": "data" } },
        "mover": { "inheritSecurityContextFrom": { "pvcConsumer": {} } }
    });
    let body = review_body("Restore", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(
        msg.contains("pvcConsumer") && msg.contains("backup source"),
        "msg was: {msg}"
    );
}
