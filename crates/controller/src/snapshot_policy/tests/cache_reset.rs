use super::*;

// --- cache reset request -------------------------------------------------

fn policy_with_reset(requested: Option<&str>, honored: Option<&str>) -> SnapshotPolicy {
    let mut policy: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": crate::consts::API_VERSION, "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "billing", "uid": "uid-pg" },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": "shared" },
            "sources": [ { "pvc": { "name": "data" } } ],
        },
    }))
    .expect("SnapshotPolicy");
    if let Some(requested) = requested {
        policy.metadata.annotations = Some(std::collections::BTreeMap::from([(
            kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION.to_string(),
            requested.to_string(),
        )]));
    }
    if let Some(honored) = honored {
        policy.status = Some(kopiur_api::snapshot_policy::SnapshotPolicyStatus {
            cache: Some(kopiur_api::snapshot_policy::PolicyCacheStatus {
                reset_request_honored: Some(honored.to_string()),
            }),
            ..Default::default()
        });
    }
    policy
}

/// The annotation can stay on the object (GitOps applies it on every sync):
/// a request is acted on once, and only a NEW value asks again.
#[test]
fn a_cache_reset_request_is_honored_once_per_value() {
    assert_eq!(pending_cache_reset(&policy_with_reset(None, None)), None);
    assert_eq!(
        pending_cache_reset(&policy_with_reset(Some("2026-07-01T00:00:00Z"), None)),
        Some("2026-07-01T00:00:00Z")
    );
    assert_eq!(
        pending_cache_reset(&policy_with_reset(
            Some("2026-07-01T00:00:00Z"),
            Some("2026-07-01T00:00:00Z")
        )),
        None
    );
    assert_eq!(
        pending_cache_reset(&policy_with_reset(
            Some("2026-08-01T00:00:00Z"),
            Some("2026-07-01T00:00:00Z")
        )),
        Some("2026-08-01T00:00:00Z")
    );
    // An honored value with the annotation removed asks for nothing.
    assert_eq!(
        pending_cache_reset(&policy_with_reset(None, Some("2026-07-01T00:00:00Z"))),
        None
    );
}
