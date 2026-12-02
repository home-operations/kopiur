use super::*;

#[test]
fn plan_policy_cascade_retain_mode_mixed_population() {
    let children = vec![
        backup_with_origin("live-produced", Origin::Scheduled),
        backup_with_origin("live-adopted", Origin::Adopted),
        backup_with_origin("live-discovered", Origin::Discovered),
        terminating(backup_with_origin("term-unstamped", Origin::Manual), false),
        terminating(backup_with_origin("term-stamped", Origin::Scheduled), true),
    ];
    let plan = plan_policy_cascade(&children, PolicyDeletePolicy::Retain);
    let stamp_and_delete: BTreeSet<String> = plan.stamp_and_delete.into_iter().collect();
    assert_eq!(
        stamp_and_delete,
        ["live-produced".to_string(), "live-adopted".to_string()]
            .into_iter()
            .collect(),
        "discovered is excluded; adopted is cascaded like produced"
    );
    assert_eq!(plan.stamp_only, vec!["term-unstamped".to_string()]);
    assert!(
        plan.delete_only.is_empty(),
        "Retain mode never bare-deletes"
    );
}

#[test]
fn plan_policy_cascade_delete_mode_mixed_population() {
    let children = vec![
        backup_with_origin("live-produced", Origin::Scheduled),
        backup_with_origin("live-adopted", Origin::Adopted),
        backup_with_origin("live-discovered", Origin::Discovered),
        terminating(backup_with_origin("term-unstamped", Origin::Manual), false),
        terminating(backup_with_origin("term-stamped", Origin::Scheduled), true),
    ];
    let plan = plan_policy_cascade(&children, PolicyDeletePolicy::Delete);
    let delete_only: BTreeSet<String> = plan.delete_only.into_iter().collect();
    assert_eq!(
        delete_only,
        ["live-produced".to_string(), "live-adopted".to_string()]
            .into_iter()
            .collect(),
        "discovered is excluded; adopted is cascaded like produced, bare-unstamped"
    );
    assert!(plan.stamp_and_delete.is_empty(), "Delete mode never stamps");
    assert!(
        plan.stamp_only.is_empty(),
        "Delete mode never touches terminating children"
    );
}

#[test]
fn plan_policy_cascade_excludes_discovered_from_every_set_live_and_terminating() {
    // Defensive: a hand-labeled discovered CR must not churn just because a
    // policy it merely resembles was deleted — neither live nor terminating.
    let children = vec![
        backup_with_origin("live-discovered", Origin::Discovered),
        terminating(
            backup_with_origin("term-discovered", Origin::Discovered),
            false,
        ),
    ];
    for mode in [PolicyDeletePolicy::Retain, PolicyDeletePolicy::Delete] {
        let plan = plan_policy_cascade(&children, mode);
        assert!(plan.stamp_and_delete.is_empty(), "{mode:?}");
        assert!(plan.stamp_only.is_empty(), "{mode:?}");
        assert!(plan.delete_only.is_empty(), "{mode:?}");
    }
}

#[test]
fn plan_policy_cascade_empty_input_is_empty_plan() {
    for mode in [PolicyDeletePolicy::Retain, PolicyDeletePolicy::Delete] {
        let plan = plan_policy_cascade(&[], mode);
        assert_eq!(plan, PolicyCascadePlan::default(), "{mode:?}");
    }
}

#[test]
fn plan_policy_cascade_only_terminating_children_yields_no_live_work_in_either_mode() {
    // The release-condition guarantee: a population of ONLY breaker-held
    // terminating children must yield empty stamp_and_delete AND empty
    // delete_only in BOTH modes, or the M3 finalizer would wait forever on
    // a mass-deletion ack that can never come once the policy is gone.
    let children = vec![
        terminating(
            backup_with_origin("held-unstamped", Origin::Scheduled),
            false,
        ),
        terminating(backup_with_origin("held-stamped", Origin::Adopted), true),
    ];
    for mode in [PolicyDeletePolicy::Retain, PolicyDeletePolicy::Delete] {
        let plan = plan_policy_cascade(&children, mode);
        assert!(plan.stamp_and_delete.is_empty(), "{mode:?}");
        assert!(plan.delete_only.is_empty(), "{mode:?}");
    }
    // Retain mode still performs its documented non-blocking side effect
    // (stamping the unstamped one so its finalizer drains quietly); Delete
    // mode touches nothing in this population at all.
    let retain_plan = plan_policy_cascade(&children, PolicyDeletePolicy::Retain);
    assert_eq!(retain_plan.stamp_only, vec!["held-unstamped".to_string()]);
    let delete_plan = plan_policy_cascade(&children, PolicyDeletePolicy::Delete);
    assert!(delete_plan.stamp_only.is_empty());
}

// -- slice_policy_cascade_batch (M3 — the per-pass execution slice) --

fn names(prefix: &str, ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| format!("{prefix}{id}")).collect()
}

#[test]
fn slice_policy_cascade_batch_takes_everything_when_cap_covers_the_whole_plan() {
    let plan = PolicyCascadePlan {
        stamp_and_delete: names("sd", &["1", "2"]),
        stamp_only: names("so", &["1", "2"]),
        delete_only: names("do", &["1", "2"]),
    };
    let batch = slice_policy_cascade_batch(&plan, 50);
    assert_eq!(batch.stamp_and_delete, plan.stamp_and_delete.as_slice());
    assert_eq!(batch.stamp_only, plan.stamp_only.as_slice());
    assert_eq!(batch.delete_only, plan.delete_only.as_slice());
}

#[test]
fn slice_policy_cascade_batch_prefers_stamp_and_delete_then_stamp_only_then_delete_only() {
    let plan = PolicyCascadePlan {
        stamp_and_delete: names("sd", &["1", "2"]),
        stamp_only: names("so", &["1", "2"]),
        delete_only: names("do", &["1", "2"]),
    };
    // Cap smaller than stamp_and_delete alone → only a truncated prefix of
    // stamp_and_delete; stamp_only/delete_only get nothing this pass.
    let tight = slice_policy_cascade_batch(&plan, 1);
    assert_eq!(tight.stamp_and_delete, &["sd1".to_string()]);
    assert!(tight.stamp_only.is_empty());
    assert!(tight.delete_only.is_empty());

    // Cap exactly covers stamp_and_delete plus part of stamp_only.
    let mid = slice_policy_cascade_batch(&plan, 3);
    assert_eq!(mid.stamp_and_delete, plan.stamp_and_delete.as_slice());
    assert_eq!(mid.stamp_only, &["so1".to_string()]);
    assert!(mid.delete_only.is_empty());

    // Cap covers everything but the last delete_only entry.
    let almost_all = slice_policy_cascade_batch(&plan, 5);
    assert_eq!(
        almost_all.stamp_and_delete,
        plan.stamp_and_delete.as_slice()
    );
    assert_eq!(almost_all.stamp_only, plan.stamp_only.as_slice());
    assert_eq!(almost_all.delete_only, &["do1".to_string()]);
}

#[test]
fn slice_policy_cascade_batch_zero_cap_takes_nothing() {
    let plan = PolicyCascadePlan {
        stamp_and_delete: names("sd", &["1"]),
        stamp_only: names("so", &["1"]),
        delete_only: names("do", &["1"]),
    };
    let batch = slice_policy_cascade_batch(&plan, 0);
    assert!(batch.stamp_and_delete.is_empty());
    assert!(batch.stamp_only.is_empty());
    assert!(batch.delete_only.is_empty());
}
