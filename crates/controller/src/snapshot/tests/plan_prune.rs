use super::*;

// -- plan_prune: the variant-aware (PrunedBy × DeletionPolicy) 5×3 matrix (M2) --

#[test]
fn plan_prune_matrix_covers_every_prunedby_x_policy_cell() {
    let cases = [
        (
            PrunedBy::Retention,
            DeletionPolicy::Delete,
            DeletionPlan::DeleteSnapshot,
        ),
        (
            PrunedBy::Retention,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::Retention,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        (
            PrunedBy::FailedHistory,
            DeletionPolicy::Delete,
            DeletionPlan::DeleteSnapshot,
        ),
        (
            PrunedBy::FailedHistory,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::FailedHistory,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        // The loud downgrade: a policy-cascade prune under an effective
        // `Delete` policy NEVER contacts the repository.
        (
            PrunedBy::PolicyCascade,
            DeletionPolicy::Delete,
            DeletionPlan::RetainSnapshotOnPolicyDelete,
        ),
        (
            PrunedBy::PolicyCascade,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::PolicyCascade,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        // A SnapshotReplication's own retention prune of its dest-side copies:
        // classifies OPERATOR exactly like Retention (bypasses guard+breaker).
        (
            PrunedBy::ReplicationRetention,
            DeletionPolicy::Delete,
            DeletionPlan::DeleteSnapshot,
        ),
        (
            PrunedBy::ReplicationRetention,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::ReplicationRetention,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        // `concurrencyPolicy: Replace` cancelling an in-flight run. The second
        // (quieter) downgrade: the victim is unfinished by construction and so
        // owns no kopia snapshot, and in the race where it committed one after
        // all we must NOT destroy it — the user asked to cancel a run in
        // progress, not to delete a backup that had just finished.
        (
            PrunedBy::ReplacedRun,
            DeletionPolicy::Delete,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::ReplacedRun,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::ReplacedRun,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        // A copy whose snapshot is already gone. Going to the repository would
        // let the stale-id self-heal delete its re-made copy (#935).
        (
            PrunedBy::MissingCopy,
            DeletionPolicy::Delete,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::MissingCopy,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::MissingCopy,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
    ];
    // The matrix is total: every PrunedBy variant × every DeletionPolicy.
    assert_eq!(cases.len(), kopiur_api::snapshot::PrunedBy::ALL.len() * 3);
    for (kind, policy, expected) in cases {
        let a = pruned(kind);
        // Every operator prune bypasses BOTH the schedule cascade guard and
        // the breaker — set both to what would otherwise divert the
        // decision, so this test also proves the prune path short-circuits
        // them for every kind, not just Retention/FailedHistory.
        let plan = plan_deletion(DeletionFacts {
            policy,
            owner: OwnerState::GoneOrReplaced,
            cascade: ScheduleDeletePolicy::Retain,
            breaker: BreakerState::Held,
            ..base_facts(&a)
        });
        assert_eq!(plan, expected, "{kind:?}/{policy:?}");
    }
}

#[test]
fn policy_cascade_stamp_bypasses_schedule_cascade_guard_not_just_the_breaker() {
    // A composite of the two "bypass" mechanisms: a policy-cascade stamp
    // must resolve via the prune path (RetainSnapshotOnPolicyDelete), NOT
    // the schedule cascade guard, even when the owner is gone/replaced and
    // the schedule cascade is set to Retain (which would otherwise produce
    // the DIFFERENT plan RetainSnapshotOnScheduleDelete).
    let a = pruned(PrunedBy::PolicyCascade);
    let plan = plan_deletion(DeletionFacts {
        policy: DeletionPolicy::Delete,
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnPolicyDelete);
}

#[test]
fn skip_cleanup_annotation_wins_over_a_policy_cascade_stamp() {
    // Decision step 1 (skip-cleanup) is absolute — it wins even over an
    // operator prune stamp.
    let a = ann(&[
        (
            PRUNED_BY_ANNOTATION,
            PrunedBy::PolicyCascade.annotation_value(),
        ),
        (SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true"),
    ]);
    let plan = plan_deletion(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::OrphanSnapshot);
}

#[test]
fn unknown_pruned_by_value_treated_external() {
    let a = ann(&[(PRUNED_BY_ANNOTATION, "garbage")]);
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    // Unrecognized value parses to None => external => the cascade guard
    // applies exactly as if no pruned-by annotation were present at all.
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn skip_cleanup_wins_even_over_held() {
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true")]);
    let plan = plan_deletion(DeletionFacts {
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::OrphanSnapshot);
}

#[test]
fn ns_terminating_default_orphan_beats_cascade_guard() {
    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced, // would otherwise trigger the guard
        cascade: ScheduleDeletePolicy::Delete, // would otherwise cascade-delete
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Orphan),
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::OrphanSnapshot);
}

#[test]
fn ns_terminating_unresolved_repo_orphans() {
    // Ports the pre-M2 fail-safe: when the repository can't be resolved while
    // the namespace terminates, the caller passes `ns_policy: None`, and that
    // must orphan regardless of the Snapshot's own policy.
    let a = BTreeMap::new();
    for policy in [
        DeletionPolicy::Delete,
        DeletionPolicy::Retain,
        DeletionPolicy::Orphan,
    ] {
        let plan = plan_deletion(DeletionFacts {
            policy,
            ns_terminating: true,
            ns_policy: None,
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::OrphanSnapshot, "{policy:?}");
    }
}

#[test]
fn ns_terminating_delete_optin_bypasses_guard_but_not_breaker() {
    let a = BTreeMap::new();
    // Guard bypassed: owner gone + cascade Retain would normally downgrade to
    // RetainSnapshotOnScheduleDelete, but ns_policy: Delete skips straight to
    // the breaker check instead.
    let allowed = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(allowed, DeletionPlan::DeleteSnapshot);

    // Not the breaker: still holdable.
    let held = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(held, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn ns_terminating_delete_optin_overrides_policy_cascade_stamp() {
    // Failure-1 regression guard (PR #272): during namespace teardown the
    // SnapshotPolicy cleanup finalizer stamps its live children `pruned-by:
    // policy-cascade` (the default `onPolicyDelete: Retain`). That IMPLICIT stamp
    // must NOT override an EXPLICIT `onNamespaceDelete: Delete` opt-in — the
    // stamped child resolves as an ordinary external destructive deletion, so a
    // `deletionPolicy: Delete` snapshot IS reclaimed, not quietly retained. On
    // HEAD (before the fix) this returned RetainSnapshotOnPolicyDelete: the bug.
    let a = pruned(PrunedBy::PolicyCascade);
    let allowed = plan_deletion(DeletionFacts {
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(allowed, DeletionPlan::DeleteSnapshot);

    // Still subject to the mass-deletion breaker, exactly like an unstamped
    // external delete under the same opt-in.
    let held = plan_deletion(DeletionFacts {
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(held, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn ns_terminating_policy_cascade_stays_nondestructive_under_default_ns_policy() {
    // The complement to the opt-in override: a `policy-cascade`-stamped child in
    // a terminating namespace under the DEFAULT ns policy (Orphan) or an
    // unresolved repository (None) stays non-destructive — the fix must not make
    // the default namespace-delete path start reclaiming data. Effective policy
    // is Delete (base_facts), so this proves the ns policy, not the stamp, wins.
    // (Passes on HEAD too — the ns-terminating Orphan/None arms short-circuit to
    // OrphanSnapshot before any prune check; this pins that invariant is kept.)
    let a = pruned(PrunedBy::PolicyCascade);
    for ns_policy in [None, Some(NamespaceDeletePolicy::Orphan)] {
        let plan = plan_deletion(DeletionFacts {
            ns_terminating: true,
            ns_policy,
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::OrphanSnapshot, "{ns_policy:?}");
    }
}

#[test]
fn ns_terminating_retention_prune_keeps_prune_semantics_never_held() {
    // A genuine OPERATOR prune (Retention/FailedHistory) in a terminating
    // namespace under `onNamespaceDelete: Delete` keeps its prune semantics: it
    // deletes on effective `Delete` and is NEVER held by the breaker, even with
    // the breaker tripping. `plan_ns_delete` routes it to `plan_prune`, not
    // `plan_external`, so the ns-teardown opt-in does not turn retention into a
    // breaker-gated mass deletion — retention must keep working during an
    // incident. This is the invariant the PolicyCascade fix must not disturb.
    for kind in [
        PrunedBy::Retention,
        PrunedBy::FailedHistory,
        PrunedBy::ReplicationRetention,
    ] {
        let a = pruned(kind);
        let plan = plan_deletion(DeletionFacts {
            ns_terminating: true,
            ns_policy: Some(NamespaceDeletePolicy::Delete),
            breaker: BreakerState::Held,
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::DeleteSnapshot, "{kind:?} never held");
    }
}
