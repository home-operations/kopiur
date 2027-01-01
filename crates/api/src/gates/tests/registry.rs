use super::*;

#[test]
fn expected_gates_are_registered_with_expected_scope_and_severity() {
    // Pins the exact contract M3's doctor consumes. A row removed, or its
    // severity/scope quietly changed, fails here rather than silently
    // changing what a cluster diagnostic reports.
    let expected: &[(&str, &str, &str, GateScope, GateSeverity)] = &[
        (
            consts::MOVER_PERMITTED_CONDITION,
            CONDITION_FALSE,
            consts::PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
            GateScope::SnapshotOrRestore,
            GateSeverity::Fail,
        ),
        (
            consts::MOVER_PERMITTED_CONDITION,
            CONDITION_FALSE,
            consts::STREAM_EXEC_NOT_PERMITTED_REASON,
            GateScope::SnapshotOrRestore,
            GateSeverity::Fail,
        ),
        (
            consts::CREDENTIALS_AVAILABLE_CONDITION,
            CONDITION_FALSE,
            consts::MISSING_CREDENTIALS_REASON,
            GateScope::SnapshotOrRestore,
            GateSeverity::Fail,
        ),
        (
            consts::CREDENTIALS_AVAILABLE_CONDITION,
            CONDITION_FALSE,
            consts::MISSING_SERVICE_ACCOUNT_REASON,
            GateScope::SnapshotOrRestore,
            GateSeverity::Fail,
        ),
        (
            consts::CREDENTIALS_AVAILABLE_CONDITION,
            CONDITION_FALSE,
            consts::MISSING_CA_BUNDLE_REASON,
            GateScope::SnapshotOrRestore,
            GateSeverity::Fail,
        ),
        (
            consts::DELETION_HELD_CONDITION,
            CONDITION_TRUE,
            consts::MASS_DELETION_BREAKER_REASON,
            GateScope::Snapshot,
            GateSeverity::Fail,
        ),
        (
            consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
            CONDITION_FALSE,
            consts::KOPIA_SERVER_REFUSED_DELETE_REASON,
            GateScope::Snapshot,
            GateSeverity::Fail,
        ),
        (
            consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
            CONDITION_FALSE,
            consts::KOPIA_SNAPSHOT_NOT_VISIBLE_REASON,
            GateScope::Snapshot,
            GateSeverity::Fail,
        ),
        (
            consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
            CONDITION_FALSE,
            consts::SNAPSHOT_REPOSITORY_UNKNOWN_REASON,
            GateScope::Snapshot,
            GateSeverity::Fail,
        ),
        (
            consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
            CONDITION_FALSE,
            consts::REPOSITORY_READ_ONLY_REASON,
            GateScope::Snapshot,
            GateSeverity::Fail,
        ),
        (
            consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
            CONDITION_FALSE,
            consts::REPOSITORY_REFUSED_BY_SERVER_REASON,
            GateScope::Snapshot,
            GateSeverity::Fail,
        ),
        (
            consts::MASS_DELETION_HELD_CONDITION,
            CONDITION_TRUE,
            consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON,
            GateScope::Repository,
            GateSeverity::Fail,
        ),
        (
            consts::REPOSITORY_WRITABLE_CONDITION,
            CONDITION_FALSE,
            consts::REPOSITORY_READ_ONLY_REASON,
            GateScope::Snapshot,
            GateSeverity::Warn,
        ),
        (
            consts::SCHEDULE_RUNNABLE_CONDITION,
            CONDITION_FALSE,
            consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
            GateScope::SnapshotSchedule,
            GateSeverity::Fail,
        ),
        (
            consts::SCHEDULE_FANOUT_CAPPED_CONDITION,
            CONDITION_TRUE,
            consts::FANOUT_TOO_LARGE_REASON,
            GateScope::SnapshotSchedule,
            GateSeverity::Fail,
        ),
        (
            consts::REPOSITORIES_READY_CONDITION,
            CONDITION_FALSE,
            consts::REPOSITORY_NOT_READY_REASON,
            GateScope::SnapshotPolicy,
            GateSeverity::Warn,
        ),
        (
            consts::SOURCE_PVC_AVAILABLE_CONDITION,
            CONDITION_FALSE,
            consts::SOURCE_PVC_MISSING_REASON,
            GateScope::Snapshot,
            GateSeverity::Fail,
        ),
        (
            consts::SECURITY_CONTEXT_RESOLVED_CONDITION,
            CONDITION_FALSE,
            consts::INHERIT_SOURCE_MISSING_REASON,
            GateScope::SnapshotOrRestore,
            GateSeverity::Fail,
        ),
        (
            consts::RESTORE_REFERENT_AVAILABLE_CONDITION,
            CONDITION_FALSE,
            consts::RESTORE_REFERENT_MISSING_REASON,
            GateScope::SnapshotOrRestore,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::WAITING_FOR_SEED_SOURCE_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::SEED_SOURCE_AUTH_CONFLICT_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::SEEDING_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::SEED_SOURCE_NOT_FOUND_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::SEED_SOURCE_EMPTY_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::SEED_INCOMPLETE_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::SEED_LEFT_EMPTY_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
        (
            consts::SEEDED_CONDITION,
            CONDITION_FALSE,
            consts::SEED_MOVER_TOO_OLD_REASON,
            GateScope::Repository,
            GateSeverity::Warn,
        ),
    ];
    assert_eq!(
        STRUCTURAL_GATES.len(),
        expected.len(),
        "a gate row was added or removed — update the pinned expectations \
             (and M3's doctor coverage) deliberately"
    );
    for (condition, status, reason, scope, severity) in expected {
        let row = STRUCTURAL_GATES
            .iter()
            .find(|g| g.condition == *condition && g.reason == *reason)
            .unwrap_or_else(|| panic!("{condition}/{reason} must be registered"));
        assert_eq!(row.blocked_status, *status, "{condition}/{reason} polarity");
        assert_eq!(row.applies_to, *scope, "{condition}/{reason} scope");
        assert_eq!(row.severity, *severity, "{condition}/{reason} severity");
    }
}

/// The #393 park must be visible to `doctor` on a `Restore` — and must not
/// make any OTHER condition read as a gate.
///
/// The registry's coarse [`StructuralGate::trips`] filter is
/// reason-agnostic, so a row registered on a condition other reconcilers
/// also write (`Ready`, `Resolved`, …) would make every unrelated reason on
/// that condition report as "a gate from a newer operator". This row's
/// condition is therefore written by exactly one gate and one reason.
#[test]
fn the_restore_referent_gate_is_restore_scoped_and_owns_its_condition() {
    let row = STRUCTURAL_GATES
        .iter()
        .find(|g| g.reason == consts::RESTORE_REFERENT_MISSING_REASON)
        .expect("the #393 referent-missing park must be registered");
    // Reachable from a Restore (the only scope whose `covers_restore` is true).
    assert!(row.applies_to.covers_restore());
    assert_eq!(row.applies_to, GateScope::SnapshotOrRestore);
    // Warn: referents applied moments apart by GitOps resolve themselves.
    assert_eq!(row.severity, GateSeverity::Warn);
    assert_eq!(row.condition, consts::RESTORE_REFERENT_AVAILABLE_CONDITION);
    assert!(row.trips(consts::RESTORE_REFERENT_AVAILABLE_CONDITION, "False"));
    assert!(!row.trips(consts::RESTORE_REFERENT_AVAILABLE_CONDITION, "True"));
    // Exactly one row owns this condition, so the coarse filter can only
    // fire for the one reason this build writes on it.
    assert_eq!(
        STRUCTURAL_GATES
            .iter()
            .filter(|g| g.condition == consts::RESTORE_REFERENT_AVAILABLE_CONDITION)
            .count(),
        1
    );
    // ...and it is NOT the `Ready` condition, which every Restore writes with
    // many reasons — registering there would misreport all of them.
    assert_ne!(row.condition, consts::READY_CONDITION);
    assert!(
        !STRUCTURAL_GATES
            .iter()
            .any(|g| g.condition == consts::READY_CONDITION)
    );
}

#[test]
fn every_scope_classifier_is_consistent() {
    // Each scope covers exactly one of the four kind families a consumer
    // reads from separate lists (work CRs, repositories, schedules,
    // policies), so a diagnostic can dispatch on scope without
    // double-listing a gate.
    for scope in [
        GateScope::SnapshotOrRestore,
        GateScope::Snapshot,
        GateScope::Repository,
        GateScope::SnapshotSchedule,
        GateScope::SnapshotPolicy,
    ] {
        let work = scope.covers_snapshot() || scope.covers_restore();
        let families = [
            work,
            scope.covers_repository(),
            scope.covers_snapshot_schedule(),
            scope.covers_snapshot_policy(),
        ];
        assert_eq!(
            families.iter().filter(|f| **f).count(),
            1,
            "{scope:?} must cover exactly one kind family, got {families:?}"
        );
    }
}

#[test]
fn severity_labels_are_stable_and_distinct() {
    assert_eq!(GateSeverity::Fail.label(), "Fail");
    assert_eq!(GateSeverity::Warn.label(), "Warn");
}

#[test]
fn the_inherit_hold_is_registered_and_the_advisory_report_is_not() {
    // #464. The HOLD — a live-pod `inheritSecurityContextFrom` that resolved
    // nothing, with no pinned fallback — is a real park a human must clear,
    // so it must be visible to `kubectl kopiur doctor` on both work kinds.
    let hits: Vec<_> = STRUCTURAL_GATES
        .iter()
        .filter(|g| {
            g.matches(
                consts::SECURITY_CONTEXT_RESOLVED_CONDITION,
                CONDITION_FALSE,
                consts::INHERIT_SOURCE_MISSING_REASON,
            )
        })
        .collect();
    assert_eq!(hits.len(), 1, "the inherit hold selects exactly one row");
    assert_eq!(hits[0].severity, GateSeverity::Fail);
    assert!(hits[0].applies_to.covers_snapshot());
    assert!(hits[0].applies_to.covers_restore());

    // …and `SecurityContextInherited` must stay OUT of the registry. It is
    // written with five advisory reasons (InheritFallback,
    // InheritPinnedNoUid, InheritOverridden, MissingRecordedIdentity,
    // RecordedPinnedNoUid), all on runs that PROCEEDED. Registering any one
    // of them would make `doctor`'s `first_gate` report the other four as
    // "blocked with a reason this plugin does not know (the operator is
    // newer than the plugin)" — a false diagnosis handed to somebody
    // mid-incident. The string is spelled out because the const is
    // deliberately controller-side, not in this crate.
    assert!(
        !STRUCTURAL_GATES
            .iter()
            .any(|g| g.condition == "SecurityContextInherited"),
        "SecurityContextInherited is advisory; registering one of its reasons would make \
             doctor false-diagnose the rest as an operator/plugin skew (#464)"
    );
}
