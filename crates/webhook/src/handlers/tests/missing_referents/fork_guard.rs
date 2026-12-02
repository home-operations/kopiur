use super::*;

fn single_repo_policy() -> Value {
    json!({
        "repository": { "kind": "ClusterRepository", "name": "onsite" },
        "sources": [ { "pvc": { "name": "data" } } ],
    })
}

fn multi_repo_policy() -> Value {
    json!({
        "repositories": [
            { "kind": "ClusterRepository", "name": "a" },
            { "kind": "ClusterRepository", "name": "b" },
        ],
        "sources": [ { "pvc": { "name": "data" } } ],
    })
}

fn multi_status(hostname: &str) -> Value {
    json!({
        "resolved": { "repositories": [
            { "repository": { "kind": "ClusterRepository", "name": "a" },
              "identity": { "username": "pg", "hostname": hostname } },
            { "repository": { "kind": "ClusterRepository", "name": "b" },
              "identity": { "username": "pg", "hostname": hostname } },
        ] },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    })
}

/// The fork guard needs the repository's identityDefaults to resolve the
/// NEW identity. With the repository missing there is nothing to resolve
/// against, so a spec-unchanged re-apply (the GitOps steady state) must
/// not be denied just because the pinned identity came from defaults the
/// webhook cannot see right now.
#[tokio::test]
async fn fork_guard_admits_an_unchanged_policy_whose_repository_is_missing() {
    // Pinned while the repository's identityDefaults.cluster was `east`.
    let status = json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing.east" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    });
    let req = update_policy_request(
        single_repo_policy(),
        json!({}),
        single_repo_policy(),
        status,
    );
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(
        resp.allowed,
        "an unchanged policy must not fork-deny on a missing repository: {}",
        resp.result.message
    );
}

/// ...but a re-identification the SPEC itself causes is still caught
/// with the repository missing: it does not depend on the repository's
/// defaults, so there is something to compare.
#[tokio::test]
async fn fork_guard_still_denies_a_spec_driven_fork_with_the_repository_missing() {
    let mut new = single_repo_policy();
    new["identity"] = json!({ "hostname": "payments" });
    let status = json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    });
    let req = update_policy_request(new, json!({}), single_repo_policy(), status);
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "a spec-driven fork must still be denied");
    assert!(
        resp.result.message.contains("payments"),
        "{}",
        resp.result.message
    );
}

/// Same pair of guarantees for the multi-repo arm: a missing member does
/// not fork-deny an unchanged policy...
#[tokio::test]
async fn multi_repo_fork_guard_admits_an_unchanged_policy_with_missing_members() {
    let req = update_policy_request(
        multi_repo_policy(),
        json!({}),
        multi_repo_policy(),
        multi_status("billing.east"),
    );
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{}", resp.result.message);
}

/// ...and still denies a spec-driven fork.
#[tokio::test]
async fn multi_repo_fork_guard_still_denies_a_spec_driven_fork_with_missing_members() {
    let mut new = multi_repo_policy();
    new["identity"] = json!({ "hostname": "payments" });
    let req = update_policy_request(new, json!({}), multi_repo_policy(), multi_status("billing"));
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "a spec-driven fork must still be denied");
}

/// `update_policy_request` with metadata labels on both sides.
fn with_labels(
    mut req: AdmissionRequest<DynamicObject>,
    old: Value,
    new: Value,
) -> AdmissionRequest<DynamicObject> {
    let labels = |v: Value| serde_json::from_value(v).expect("labels decode");
    if let Some(o) = req.object.as_mut() {
        o.metadata.labels = Some(labels(new));
    }
    if let Some(o) = req.old_object.as_mut() {
        o.metadata.labels = Some(labels(old));
    }
    req
}

fn single_status_with_history() -> Value {
    json!({
        "resolved": { "identity": { "username": "pg", "hostname": "east" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    })
}

/// PR #705 review (P1 "Backup history can split silently"): labels and
/// annotations reach a policy's identity ONLY through the repository's
/// `identityDefaults` CEL (`hostnameExpr: "labels['site']"`). With the
/// repository missing those defaults are unknowable, so a label change on
/// a policy with history cannot be shown identity-preserving. Admitting it
/// would let the controller silently re-identify the policy once the
/// repository exists — so it is denied until the repository exists, or
/// acknowledged.
#[tokio::test]
async fn fork_guard_denies_a_label_change_it_cannot_check_with_the_repository_missing() {
    let req = with_labels(
        update_policy_request(
            single_repo_policy(),
            json!({}),
            single_repo_policy(),
            single_status_with_history(),
        ),
        json!({ "site": "east" }),
        json!({ "site": "west" }),
    );
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(
        !resp.allowed,
        "a label change the missing repository's identityDefaults could read must not \
             be admitted unchecked"
    );
    let msg = &resp.result.message;
    assert!(msg.contains("ClusterRepository/onsite"), "{msg}");
    assert!(msg.contains("allow-identity-change"), "{msg}");
}

/// The same edit, acknowledged, is admitted: the ack is the release valve.
#[tokio::test]
async fn an_acknowledged_label_change_is_admitted_with_the_repository_missing() {
    let req = with_labels(
        update_policy_request(
            single_repo_policy(),
            json!({ "kopiur.home-operations.com/allow-identity-change": "true" }),
            single_repo_policy(),
            single_status_with_history(),
        ),
        json!({ "site": "east" }),
        json!({ "site": "west" }),
    );
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{}", resp.result.message);
}

/// Unchanged labels stay the GitOps steady state: admitted.
#[tokio::test]
async fn unchanged_labels_are_admitted_with_the_repository_missing() {
    let req = with_labels(
        update_policy_request(
            single_repo_policy(),
            json!({}),
            single_repo_policy(),
            single_status_with_history(),
        ),
        json!({ "site": "east" }),
        json!({ "site": "east" }),
    );
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{}", resp.result.message);
}

/// Removing a literal `spec.identity.hostname` that happened to equal the
/// namespace default compares equal with no defaults, yet under the
/// missing repository's `hostnameExpr` the identity would change. Also
/// uncheckable, also denied.
#[tokio::test]
async fn removing_an_identity_override_is_denied_with_the_repository_missing() {
    let mut old = single_repo_policy();
    old["identity"] = json!({ "hostname": "billing" });
    let status = json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    });
    let req = update_policy_request(single_repo_policy(), json!({}), old, status);
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "{}", resp.result.message);
}

/// The multi-repo arm gets the same protection for a missing member.
#[tokio::test]
async fn multi_repo_label_change_is_denied_with_missing_members() {
    let req = with_labels(
        update_policy_request(
            multi_repo_policy(),
            json!({}),
            multi_repo_policy(),
            multi_status("billing"),
        ),
        json!({ "site": "east" }),
        json!({ "site": "west" }),
    );
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "{}", resp.result.message);
    assert!(
        resp.result.message.contains("ClusterRepository/a"),
        "{}",
        resp.result.message
    );
}
