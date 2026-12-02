use super::*;

// --- identity hardening ----------------------------------------------------

#[tokio::test]
async fn create_with_bad_identity_override_is_rejected() {
    // A '@' in an explicit username override would misparse — rejected at admission
    // (client-free path, no cluster needed).
    let spec = json!({
        "repository": { "kind": "Repository", "name": "r" },
        "identity": { "username": "bad@user" },
        "sources": [ { "pvc": { "name": "data" } } ],
    });
    let req = admission_request("SnapshotPolicy", spec);
    let resp = dispatch(&req, None).await;
    assert!(!resp.allowed, "bad identity override must be rejected");
    assert!(
        resp.result
            .message
            .contains("not a valid kopia identity component"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn multi_repo_policy_create_is_admitted() {
    // The e2e-visible admission contract with the M7 feature gate LIFTED:
    // a well-formed `spec.repositories` policy is ALLOWED (the client-free
    // path — the same shared validator the controller re-runs). Namespaced
    // refs only: a ClusterRepository member would (correctly) fail closed
    // on the tenancy check with no client.
    let spec = json!({
        "repositories": [
            { "kind": "Repository", "name": "nas" },
            { "kind": "Repository", "name": "offsite" },
        ],
        "sources": [ { "pvc": { "name": "data" } } ],
    });
    let req = admission_request("SnapshotPolicy", spec);
    let resp = dispatch(&req, None).await;
    assert!(
        resp.allowed,
        "well-formed multi-repo policy must be admitted: {:?}",
        resp.result.message
    );

    // …while the hooks × repositories quiesce refusal stays.
    let hooked = json!({
        "repositories": [ { "name": "nas" }, { "name": "offsite" } ],
        "sources": [ { "pvc": { "name": "data" } } ],
        "hooks": { "beforeSnapshot": [ { "workloadExec": {
            "podSelector": { "matchLabels": { "app": "pg" } },
            "command": ["true"],
        } } ] },
    });
    let req = admission_request("SnapshotPolicy", hooked);
    let resp = dispatch(&req, None).await;
    assert!(!resp.allowed, "hooks × repositories must stay refused");
    assert!(
        resp.result.message.contains("SnapshotReplication"),
        "the refusal must point at the supported alternative: {:?}",
        resp.result.message
    );
}

fn source(path_override: Option<&str>) -> Value {
    match path_override {
        Some(p) => json!({ "pvc": { "name": "data" }, "sourcePathOverride": p }),
        None => json!({ "pvc": { "name": "data" } }),
    }
}

fn policy_spec(path_override: Option<&str>) -> Value {
    json!({
        "repository": { "kind": "Repository", "name": "r" },
        "sources": [ source(path_override) ],
    })
}

fn status_with_history(has_history: bool) -> Value {
    let mut s = json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing" } }
    });
    if has_history {
        s["lastSuccessfulSnapshot"] = json!("2026-06-19T00:00:00Z");
    }
    s
}

#[tokio::test]
async fn source_path_fork_on_policy_with_history_is_rejected() {
    // The PVC's effective path changes (/pvc/data → /data) on a policy that has
    // produced snapshots. This path is pure (no CEL), so the guard fires with no
    // client.
    let req = update_policy_request(
        policy_spec(Some("/data")),
        json!({}),
        policy_spec(None),
        status_with_history(true),
    );
    let resp = dispatch(&req, None).await;
    assert!(!resp.allowed, "path re-identification must be rejected");
    assert!(
        resp.result
            .message
            .contains("new snapshots start a separate history"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn source_path_fork_is_allowed_with_ack_annotation() {
    let req = update_policy_request(
        policy_spec(Some("/data")),
        json!({ "kopiur.home-operations.com/allow-identity-change": "yes" }),
        policy_spec(None),
        status_with_history(true),
    );
    let resp = dispatch(&req, None).await;
    assert!(
        resp.allowed,
        "acknowledged re-identification must be allowed"
    );
}

#[tokio::test]
async fn source_path_change_is_allowed_without_history() {
    // No successful snapshot yet → nothing to orphan → allowed (typo-fix case).
    let req = update_policy_request(
        policy_spec(Some("/data")),
        json!({}),
        policy_spec(None),
        status_with_history(false),
    );
    let resp = dispatch(&req, None).await;
    assert!(
        resp.allowed,
        "no-history edit must be allowed: {:?}",
        resp.result.message
    );
}
