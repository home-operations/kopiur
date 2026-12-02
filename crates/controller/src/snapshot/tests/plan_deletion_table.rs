use super::*;

// -- table test: every meaningful row of the decision matrix -------------

/// One row of the decision matrix: the facts that matter for that row plus
/// the expected [`DeletionPlan`]. `skip`/`pruned` build the annotations map;
/// everything else maps 1:1 onto [`DeletionFacts`].
struct Row {
    policy: DeletionPolicy,
    owner: OwnerState,
    cascade: ScheduleDeletePolicy,
    pruned: Option<PrunedBy>,
    skip: bool,
    ns_terminating: bool,
    ns_policy: Option<NamespaceDeletePolicy>,
    breaker: BreakerState,
    expected: DeletionPlan,
}

#[test]
fn plan_deletion_table_covers_every_meaningful_row() {
    use DeletionPlan::*;
    use DeletionPolicy as P;
    use NamespaceDeletePolicy as NDP;
    use OwnerState as O;
    use ScheduleDeletePolicy as SDP;

    let rows = [
        // -- namespace terminating, ns_policy unresolved (None): always Orphan,
        // whatever the per-CR policy.
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Retain,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- namespace terminating, ns_policy Orphan (default): always Orphan.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Orphan),
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- namespace terminating, ns_policy Delete (opt-in cascade): bypasses
        // the schedule cascade guard, but NOT the breaker/prune logic.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::Retention),
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Held,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- live namespace, owner gone/replaced, external (no prune): cascade
        // guard applies.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshotOnScheduleDelete,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- live namespace, owner gone/replaced, operator-pruned: guard bypassed.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::Retention),
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::FailedHistory),
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::Retention),
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- live namespace, owner Alive: plain external, breaker gates Delete
        // only.
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Retain,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: OrphanSnapshot,
        },
        // -- live namespace, no schedule owner at all: same as Alive.
        Row {
            policy: P::Delete,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Retain,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- skip-cleanup: absolute, beats everything else including Held and
        // ns-terminating.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: true,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: true,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
    ];

    for (i, row) in rows.iter().enumerate() {
        let mut a = BTreeMap::new();
        if let Some(p) = row.pruned {
            a.insert(
                PRUNED_BY_ANNOTATION.to_string(),
                p.annotation_value().to_string(),
            );
        }
        if row.skip {
            a.insert(
                SKIP_SNAPSHOT_CLEANUP_ANNOTATION.to_string(),
                "true".to_string(),
            );
        }
        let plan = plan_deletion(DeletionFacts {
            policy: row.policy,
            annotations: &a,
            owner: row.owner,
            cascade: row.cascade,
            ns_terminating: row.ns_terminating,
            ns_policy: row.ns_policy,
            breaker: row.breaker,
        });
        assert_eq!(plan, row.expected, "row {i}");
    }
}
