use super::*;

#[test]
fn file_count_rule_unknown_is_absent() {
    // Nothing recorded ⇒ None (not a bogus 0).
    assert_eq!(snapshot_file_count(&stats(None, None, None)), None);
    // Any category present ⇒ Some, missing categories treated as 0.
    assert_eq!(snapshot_file_count(&stats(Some(3), None, None)), Some(3));
    assert_eq!(
        snapshot_file_count(&stats(Some(3), Some(1), Some(6))),
        Some(10)
    );
    // All-zero-but-present is a measured 0, not unknown.
    assert_eq!(
        snapshot_file_count(&stats(Some(0), Some(0), Some(0))),
        Some(0)
    );
}

#[test]
fn latest_per_policy_edge_cases() {
    // Empty.
    assert!(latest_per_policy(&[]).is_empty());

    // All failed ⇒ nothing.
    let all_failed = vec![Arc::new(snapshot_cr(
        "apps",
        "x",
        Some("daily"),
        serde_json::json!({ "phase": "Failed", "timing": { "endTime": END_TIME } }),
    ))];
    assert!(latest_per_policy(&all_failed).is_empty());

    // Missing endTime ⇒ excluded.
    let no_end = vec![Arc::new(snapshot_cr(
        "apps",
        "x",
        Some("daily"),
        serde_json::json!({ "phase": "Succeeded", "stats": { "sizeBytes": 1 } }),
    ))];
    assert!(latest_per_policy(&no_end).is_empty());

    // No policyRef ⇒ excluded.
    let no_policy = vec![Arc::new(snapshot_cr(
        "apps",
        "x",
        None,
        succeeded_status(1, 1, END_TIME),
    ))];
    assert!(latest_per_policy(&no_policy).is_empty());

    // Two policies in two namespaces ⇒ one row each, deterministic order.
    let snaps = vec![
        Arc::new(snapshot_cr(
            "b-ns",
            "s1",
            Some("p2"),
            succeeded_status(2, 2, END_TIME),
        )),
        Arc::new(snapshot_cr(
            "a-ns",
            "s2",
            Some("p1"),
            succeeded_status(1, 1, END_TIME),
        )),
    ];
    let out = latest_per_policy(&snaps);
    assert_eq!(out.len(), 2);
    assert_eq!(
        (out[0].namespace.as_str(), out[0].policy.as_str()),
        ("a-ns", "p1")
    );
    assert_eq!(
        (out[1].namespace.as_str(), out[1].policy.as_str()),
        ("b-ns", "p2")
    );
}

#[test]
fn pinned_repo_kind_name_unknown_when_unpinned() {
    use kopiur_api::common::RepositoryKind;
    assert_eq!(
        pinned_repo_kind_name(None),
        ("unknown", "unknown".to_string())
    );
    let cluster = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "offsite".into(),
        namespace: None,
    };
    assert_eq!(
        pinned_repo_kind_name(Some(&cluster)),
        ("ClusterRepository", "offsite".to_string())
    );
}
