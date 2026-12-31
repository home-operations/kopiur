use super::*;

// -- counts_toward_breaker -------------------------------------------------

#[test]
fn counts_toward_breaker_external_delete_is_true() {
    let a = BTreeMap::new();
    assert!(counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_pruned_is_false() {
    let a = pruned(PrunedBy::Retention);
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_retain_and_orphan_are_false() {
    let a = BTreeMap::new();
    for policy in [DeletionPolicy::Retain, DeletionPolicy::Orphan] {
        assert!(
            !counts_toward_breaker(DeletionFacts {
                policy,
                ..base_facts(&a)
            }),
            "{policy:?}"
        );
    }
}

#[test]
fn counts_toward_breaker_skip_annotated_is_false() {
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true")]);
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_cascade_retained_is_false() {
    // The cascade-wave-does-not-inflate-count guarantee: an owner-gone Retain
    // downgrade must not itself count as a pending destructive deletion.
    let a = BTreeMap::new();
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_policy_cascade_stamp_is_false_in_live_namespace() {
    // In a LIVE namespace a `policy-cascade` stamp is quiet-retained
    // (RetainSnapshotOnPolicyDelete), never a destructive delete, so it does not
    // count toward the breaker — even though `PolicyCascade` (unlike
    // Retention/FailedHistory) is no longer blanket-exempted. The plan check,
    // not a stamp short-circuit, is what excludes it here.
    let a = pruned(PrunedBy::PolicyCascade);
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_policy_cascade_stamp_is_true_under_ns_teardown_delete() {
    // The gap this fix closes (PR #272): during a namespace teardown with the
    // explicit `onNamespaceDelete: Delete` opt-in, a `policy-cascade`-stamped
    // child resolves to an external destructive DeleteSnapshot
    // (plan_ns_delete → plan_external), so it MUST count toward the per-repo
    // mass-deletion breaker exactly like an unstamped external child — otherwise
    // a large teardown that stamps all its children mass-deletes kopia data with
    // NO breaker hold and NO ack. On HEAD this returned false (any pruned-by was
    // blanket-exempt), silently nullifying the breaker in the common case.
    let a = pruned(PrunedBy::PolicyCascade);
    assert!(counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_retention_prune_stays_exempt_even_under_ns_teardown_delete() {
    // The stamp-exemption exists for OPERATOR prunes: Retention (and
    // FailedHistory) are bounded, deliberate, steady-state deletes that must
    // keep working during an incident and are NEVER held. That exemption holds
    // EVERYWHERE — including a terminating namespace under `Delete` — so an
    // operator prune never trips the breaker.
    for kind in [
        PrunedBy::Retention,
        PrunedBy::FailedHistory,
        PrunedBy::ReplicationRetention,
    ] {
        let a = pruned(kind);
        assert!(
            !counts_toward_breaker(DeletionFacts {
                policy: DeletionPolicy::Delete,
                ns_terminating: true,
                ns_policy: Some(NamespaceDeletePolicy::Delete),
                ..base_facts(&a)
            }),
            "{kind:?} must stay breaker-exempt under ns-teardown Delete"
        );
    }
}

#[test]
fn breaker_relevant_classifies_every_pruned_by_variant() {
    // The single source of truth for stamp exemption, pinned over PrunedBy::ALL
    // so a new variant cannot ship without a deliberate row here (the match in
    // `breaker_relevant` won't compile until classified, and this won't pass
    // until the expected set is updated). Operator prunes (retention,
    // failed-history, replication-retention, replaced-run,
    // replication-missing-copy) are exempt;
    // unstamped and policy-cascade count.
    use kopiur_api::snapshot::PrunedBy;
    assert!(super::plan::breaker_relevant(None), "unstamped is external");
    let relevant: Vec<_> = PrunedBy::ALL
        .iter()
        .filter(|p| super::plan::breaker_relevant(Some(**p)))
        .map(|p| p.annotation_value())
        .collect();
    assert_eq!(relevant, ["policy-cascade"]);
    let exempt: Vec<_> = PrunedBy::ALL
        .iter()
        .filter(|p| !super::plan::breaker_relevant(Some(**p)))
        .map(|p| p.annotation_value())
        .collect();
    assert_eq!(
        exempt,
        [
            "retention",
            "failed-history",
            "replication-retention",
            "replaced-run",
            "replication-missing-copy"
        ]
    );
}

#[test]
fn counts_toward_breaker_policy_cascade_stamp_is_false_under_ns_teardown_orphan() {
    // Complement to the Delete case: under the DEFAULT ns policy (Orphan) or an
    // unresolved repository (None), a terminating `policy-cascade` child plans
    // OrphanSnapshot — non-destructive — so it must NOT count toward the breaker.
    let a = pruned(PrunedBy::PolicyCascade);
    for ns_policy in [None, Some(NamespaceDeletePolicy::Orphan)] {
        assert!(
            !counts_toward_breaker(DeletionFacts {
                policy: DeletionPolicy::Delete,
                ns_terminating: true,
                ns_policy,
                ..base_facts(&a)
            }),
            "{ns_policy:?}"
        );
    }
}
