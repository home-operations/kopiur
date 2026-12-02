use super::deployment::{delay_knob_patch, rollout_complete, tolerate_api_error};
use super::*;
use k8s_openapi::api::apps::v1::Deployment;

/// Every [`MoverOp`] must map to a distinct, lowerCamelCase key — the shape
/// the fixture entrypoint matches (`"operation":{"<key>":`).
#[test]
fn wire_keys_are_distinct_lower_camel_case() {
    let all = [
        MoverOp::Snapshot,
        MoverOp::Restore,
        MoverOp::PartialRestore,
        MoverOp::SnapshotDelete,
        MoverOp::SnapshotDeleteBatch,
        MoverOp::BootstrapRepository,
        MoverOp::Maintenance,
        MoverOp::SnapshotPin,
        MoverOp::Verify,
        MoverOp::Replicate,
        MoverOp::BrowseSession,
        MoverOp::SnapshotReplicate,
    ];
    let keys: std::collections::BTreeSet<&str> = all.iter().map(|o| o.wire_key()).collect();
    assert_eq!(keys.len(), all.len(), "duplicate MoverOp::wire_key");
    for key in keys {
        let first = key.chars().next().expect("non-empty key");
        assert!(
            first.is_ascii_lowercase() && key.chars().all(|c| c.is_ascii_alphanumeric()),
            "`{key}` is not the camelCase discriminant serde renders for Operation"
        );
    }
}

#[test]
fn ops_value_is_none_for_the_unfiltered_default() {
    assert_eq!(ops_value(&[]), None);
    assert_eq!(
        ops_value(&[MoverOp::Snapshot, MoverOp::Restore]).as_deref(),
        Some("snapshot,restore")
    );
}

fn deployment(
    generation: i64,
    observed: i64,
    replicas: i32,
    updated: i32,
    available: i32,
) -> Deployment {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "kopiur-controller", "generation": generation },
        "spec": { "replicas": 1, "selector": { "matchLabels": {} },
                  "template": { "metadata": {}, "spec": { "containers": [] } } },
        "status": {
            "observedGeneration": observed,
            "replicas": replicas,
            "updatedReplicas": updated,
            "availableReplicas": available,
        },
    }))
    .expect("valid Deployment")
}

/// The whole point of the custom wait: a status that predates the patch must
/// NOT count as rolled out, however healthy it looks.
#[test]
fn rollout_is_incomplete_until_the_new_generation_is_observed() {
    // Fully healthy, but the controller has not seen generation 7 yet — this
    // is exactly the stale-status window that would hand a scenario the old
    // (fast-mover) pod.
    assert!(!rollout_complete(&deployment(7, 6, 1, 1, 1), 7));
    assert!(rollout_complete(&deployment(7, 7, 1, 1, 1), 7));
}

/// Mid-rollout the old pod is still up (surge ⇒ replicas > desired), or the
/// new one is not available yet.
#[test]
fn rollout_is_incomplete_while_old_or_unready_pods_remain() {
    assert!(
        !rollout_complete(&deployment(7, 7, 2, 1, 1), 7),
        "surge pod"
    );
    assert!(
        !rollout_complete(&deployment(7, 7, 1, 1, 0), 7),
        "new pod not available"
    );
    assert!(
        !rollout_complete(&deployment(7, 7, 1, 0, 1), 7),
        "new pod not yet updated"
    );
}

/// A Deployment with no status at all (freshly created) is not rolled out.
#[test]
fn rollout_is_incomplete_without_status() {
    let mut d = deployment(1, 1, 1, 1, 1);
    d.status = None;
    assert!(!rollout_complete(&d, 1));
}

/// Setting writes `stringData` (write-only, folded into `data` server-side);
/// clearing nulls the `data` keys. An unset ops filter must CLEAR a previous
/// one, not silently inherit it into the next window.
#[test]
fn delay_knob_patch_sets_via_string_data_and_clears_via_data_nulls() {
    let set = delay_knob_patch(Some(45), Some("snapshot"));
    assert_eq!(set["stringData"][DELAY_ENV], "45");
    assert_eq!(set["stringData"][DELAY_OPS_ENV], "snapshot");
    assert!(set.get("data").is_none(), "must not write `data` directly");

    let unfiltered = delay_knob_patch(Some(45), None);
    assert_eq!(
        unfiltered["stringData"][DELAY_OPS_ENV], "",
        "an unset filter must blank a previous one"
    );

    let clear = delay_knob_patch(None, None);
    assert!(clear["data"][DELAY_ENV].is_null());
    assert!(clear["data"][DELAY_OPS_ENV].is_null());
    assert!(
        clear.get("stringData").is_none(),
        "clearing goes through `data` nulls; `stringData` cannot remove a key"
    );
}

/// A missing Secret is only benign when CLEARING — otherwise the fixture
/// would degrade silently to the 60s image default.
#[test]
fn only_a_404_while_clearing_is_tolerated() {
    assert!(tolerate_api_error(404, true));
    assert!(!tolerate_api_error(404, false), "404 while setting is real");
    assert!(
        !tolerate_api_error(403, true),
        "RBAC denial is never benign"
    );
    assert!(!tolerate_api_error(409, true));
    assert!(!tolerate_api_error(500, true));
}

#[test]
fn builder_defaults_target_the_shared_filesystem_creds_secret() {
    let cfg = SlowMover::new(Duration::from_secs(5));
    assert_eq!(cfg.creds_secrets, vec![DEFAULT_CREDS_SECRET.to_string()]);
    assert!(cfg.ops.is_empty(), "the default delays every operation");
    let cfg = cfg.creds_secrets(&["a", "b"]).ops(&[MoverOp::Snapshot]);
    assert_eq!(cfg.creds_secrets, vec!["a".to_string(), "b".to_string()]);
    assert_eq!(cfg.ops, vec![MoverOp::Snapshot]);
}
