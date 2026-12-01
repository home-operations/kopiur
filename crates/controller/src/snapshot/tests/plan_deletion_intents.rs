use super::*;

// --- plan_deletion: the mass-deletion-protection decision table (M2) ----
//
// Decision order under test (see `plan_deletion`'s doc comment for the full
// table): (1) skip-cleanup annotation, absolute; (2) namespace-terminating
// cascade; (3) schedule cascade guard; (4) operator prune; (5)/(6) external
// destructive/non-destructive with the mass-deletion breaker.

// -- ported: the pre-M2 plan_deletion(policy, annotations) tests ---------

#[test]
fn delete_policy_plans_snapshot_delete() {
    let a = BTreeMap::new();
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Delete,
            ..base_facts(&a)
        }),
        DeletionPlan::DeleteSnapshot
    );
}

#[test]
fn retain_policy_plans_retain() {
    let a = BTreeMap::new();
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Retain,
            ..base_facts(&a)
        }),
        DeletionPlan::RetainSnapshot
    );
}

#[test]
fn orphan_policy_plans_orphan() {
    let a = BTreeMap::new();
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Orphan,
            ..base_facts(&a)
        }),
        DeletionPlan::OrphanSnapshot
    );
}

#[test]
fn skip_annotation_overrides_delete_to_orphan() {
    // The repo-offline escape hatch: even Delete becomes Orphan so we never
    // contact a dead repository.
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true")]);
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Delete,
            ..base_facts(&a)
        }),
        DeletionPlan::OrphanSnapshot
    );
}

#[test]
fn skip_annotation_overrides_every_policy() {
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "")]);
    for policy in [
        DeletionPolicy::Delete,
        DeletionPolicy::Retain,
        DeletionPolicy::Orphan,
    ] {
        assert_eq!(
            plan_deletion(DeletionFacts {
                policy,
                ..base_facts(&a)
            }),
            DeletionPlan::OrphanSnapshot,
            "{policy:?}"
        );
    }
}

#[test]
fn unrelated_annotations_do_not_trigger_skip() {
    let a = ann(&[("kopiur.home-operations.com/other", "x")]);
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Delete,
            ..base_facts(&a)
        }),
        DeletionPlan::DeleteSnapshot
    );
}

// -- ported: the pre-M2 namespace_delete_plan tests ----------------------

#[test]
fn non_terminating_namespace_keeps_the_per_snapshot_plan() {
    // A lone `kubectl delete snapshot` (namespace healthy) honors the
    // Snapshot's own plan regardless of the repository's onNamespaceDelete
    // policy (or whether it could even be resolved).
    let a = BTreeMap::new();
    for ns_policy in [
        None,
        Some(NamespaceDeletePolicy::Orphan),
        Some(NamespaceDeletePolicy::Delete),
    ] {
        for (policy, expected) in [
            (DeletionPolicy::Delete, DeletionPlan::DeleteSnapshot),
            (DeletionPolicy::Retain, DeletionPlan::RetainSnapshot),
            (DeletionPolicy::Orphan, DeletionPlan::OrphanSnapshot),
        ] {
            let plan = plan_deletion(DeletionFacts {
                policy,
                ns_terminating: false,
                ns_policy,
                ..base_facts(&a)
            });
            assert_eq!(plan, expected, "{policy:?}/{ns_policy:?}");
        }
    }
}

// -- named intent tests (approved semantics) -----------------------------

#[test]
fn external_owner_gone_delete_downgrades_to_cascade_guard_retain() {
    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn external_owner_exists_but_terminating_downgrades() {
    // Foreground-cascade: the schedule still exists (same uid) but is itself
    // terminating — GC hasn't reaped this Snapshot yet, but the schedule is
    // as good as gone.
    let owner_ref = schedule_owner_ref_fixture("sched-uid");
    let sched = schedule_fixture("sched-uid", true);
    let owner = owner_state_from(Some(&sched), &owner_ref);
    assert_eq!(owner, OwnerState::GoneOrReplaced);

    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn external_owner_uid_mismatch_downgrades() {
    // kro-style delete+recreate: a same-name schedule exists but with a
    // different uid, so the ownerRef points at a schedule that's really gone.
    let owner_ref = schedule_owner_ref_fixture("old-uid");
    let sched = schedule_fixture("new-uid", false);
    let owner = owner_state_from(Some(&sched), &owner_ref);
    assert_eq!(owner, OwnerState::GoneOrReplaced);

    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn cascade_delete_opt_in_still_deletes_when_owner_gone() {
    let a = BTreeMap::new();
    let allowed = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Delete,
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(allowed, DeletionPlan::DeleteSnapshot);

    // ...and still holdable: the opt-in cascade is still an external
    // deletion, so the breaker applies to it exactly as it would without the
    // cascade in play.
    let held = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Delete,
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(held, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn single_external_delete_with_live_schedule_unchanged() {
    // Status quo: an Alive owner never puts the cascade guard in play, so a
    // lone external delete plans exactly as it did pre-M2.
    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::Alive,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::DeleteSnapshot);
}

#[test]
fn operator_pruned_bypasses_guard_and_breaker() {
    for kind in [
        PrunedBy::Retention,
        PrunedBy::FailedHistory,
        PrunedBy::ReplicationRetention,
    ] {
        let a = pruned(kind);
        let plan = plan_deletion(DeletionFacts {
            owner: OwnerState::GoneOrReplaced, // would otherwise trigger the guard
            cascade: ScheduleDeletePolicy::Retain, // would otherwise downgrade
            breaker: BreakerState::Held,       // would otherwise hold
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::DeleteSnapshot, "{kind:?}");
    }
}

#[test]
fn breaker_never_holds_retain_or_orphan() {
    let a = BTreeMap::new();
    for policy in [DeletionPolicy::Retain, DeletionPolicy::Orphan] {
        let plan = plan_deletion(DeletionFacts {
            policy,
            breaker: BreakerState::Held,
            ..base_facts(&a)
        });
        assert_ne!(plan, DeletionPlan::HoldSnapshotDeletion, "{policy:?}");
    }
}

#[test]
fn orphaned_ownerref_children_get_their_own_policy() {
    // NoScheduleOwner: manual/discovered/`--cascade=orphan` children never
    // consult the cascade guard, whatever `cascade` happens to carry.
    let a = BTreeMap::new();
    for (policy, expected) in [
        (DeletionPolicy::Delete, DeletionPlan::DeleteSnapshot),
        (DeletionPolicy::Retain, DeletionPlan::RetainSnapshot),
        (DeletionPolicy::Orphan, DeletionPlan::OrphanSnapshot),
    ] {
        let plan = plan_deletion(DeletionFacts {
            policy,
            owner: OwnerState::NoScheduleOwner,
            cascade: ScheduleDeletePolicy::Retain,
            ..base_facts(&a)
        });
        assert_eq!(plan, expected, "{policy:?}");
    }
}

// -- Adopted origin: deletion planning (M5) -------------------------------
//
// `Origin::Adopted` rows run through `plan_deletion` exactly like a produced
// (Scheduled/Manual) row once `effective_deletion_policy` has resolved their
// policy — unlike Discovered, they are NOT forced to Retain. These lock that
// in end-to-end: `effective_deletion_policy(_, Some(Origin::Adopted))` feeding
// `plan_deletion`/`counts_toward_breaker`.

#[test]
fn adopted_external_delete_with_no_schedule_owner_deletes() {
    // Adopted rows are NOT forced-Retain like Discovered: an external delete
    // with no schedule owner and the breaker allowed deletes exactly like a
    // produced row's would.
    let a = BTreeMap::new();
    let policy = effective_deletion_policy(None, Some(Origin::Adopted));
    assert_eq!(policy, DeletionPolicy::Delete);
    let plan = plan_deletion(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::DeleteSnapshot);
}

#[test]
fn adopted_external_delete_counts_toward_and_is_held_by_the_breaker() {
    // Adopted external deletes count toward the per-repo mass-deletion breaker
    // exactly like produced ones — the breaker doesn't special-case origin.
    let a = BTreeMap::new();
    let policy = effective_deletion_policy(None, Some(Origin::Adopted));

    assert!(counts_toward_breaker(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        ..base_facts(&a)
    }));

    // Over threshold + unacked ⇒ held, never silently deleted.
    let plan = plan_deletion(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn adopted_retention_prune_deletes_never_held() {
    // Retention is the whole point of adoption: an operator retention prune on
    // an adopted row deletes even with the breaker Held (operator prunes always
    // bypass the breaker, same as any produced row).
    let a = pruned(PrunedBy::Retention);
    let policy = effective_deletion_policy(Some(DeletionPolicy::Delete), Some(Origin::Adopted));
    let plan = plan_deletion(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::DeleteSnapshot);
}

#[test]
fn adopted_policy_cascade_prune_retains_kopia_data() {
    // A SnapshotPolicy-deletion cascade keeps kopia data even for an adopted
    // row: the loud downgrade (RetainSnapshotOnPolicyDelete) fires for Adopted
    // exactly as it does for a produced row under an effective Delete policy.
    let a = pruned(PrunedBy::PolicyCascade);
    let policy = effective_deletion_policy(None, Some(Origin::Adopted));
    let plan = plan_deletion(DeletionFacts {
        policy,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnPolicyDelete);
}
