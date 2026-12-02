use super::*;

#[tokio::test]
async fn maintenance_bad_cron_denied() {
    let spec = json!({
        "repository": { "kind": "Repository", "name": "nas" },
        "schedule": {
            "quick": { "cron": "nope" },
            "full": { "cron": "0 3 * * 0" }
        }
    });
    let body = review_body("Maintenance", "kopia-system", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
}

#[tokio::test]
async fn cluster_repository_all_false_denied() {
    let spec = json!({
        "backend": { "filesystem": { "path": "/r" } },
        "encryption": { "passwordSecretRef": { "name": "s", "namespace": "kopia-system" } },
        "allowedNamespaces": { "all": false }
    });
    let body = review_body("ClusterRepository", "", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
}

#[tokio::test]
async fn cluster_repository_valid_allowed() {
    let spec = json!({
        "backend": { "filesystem": { "path": "/r" } },
        "encryption": { "passwordSecretRef": { "name": "s", "namespace": "kopia-system" } },
        "allowedNamespaces": { "all": true }
    });
    let body = review_body("ClusterRepository", "", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
}

#[tokio::test]
async fn repository_valid_allowed() {
    let spec = json!({
        "backend": { "filesystem": { "path": "/r" } },
        "encryption": { "passwordSecretRef": { "name": "s" } }
    });
    let body = review_body("Repository", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
}

#[tokio::test]
async fn repository_server_insecure_without_ack_denied() {
    // The no-auth server is a footgun (full read/write/delete of all backups);
    // it must be explicitly acknowledged at admission.
    let spec = json!({
        "backend": { "s3": { "bucket": "b" } },
        "encryption": { "passwordSecretRef": { "name": "s" } },
        "server": { "auth": { "insecure": {} } }
    });
    let body = review_body("Repository", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("acknowledgeInsecure"), "msg was: {msg}");
}

#[tokio::test]
async fn repository_server_generate_allowed() {
    let spec = json!({
        "backend": { "s3": { "bucket": "b" } },
        "encryption": { "passwordSecretRef": { "name": "s" } },
        "server": { "auth": { "generate": {} }, "service": { "type": "ClusterIP" } }
    });
    let body = review_body("Repository", "billing", "u", spec);
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
}
