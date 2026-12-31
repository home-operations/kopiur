// --- gate ↔ writer drift guard ----------------------------------------------

/// Every row of the shared structural-gate registry, paired with the reconciler
/// site that actually stamps it.
///
/// The registry is the contract `kubectl kopiur doctor` reads (#359). It is
/// data, so nothing stops the two halves drifting apart in either direction: a
/// row nobody writes (doctor watches for a condition that can never appear), or
/// a writer nobody registered (the CLI is blind to a real gate — the original
/// bug). This table is the pinned second opinion. Adding a gate means touching
/// the registry, the writer, AND this table.
///
/// Tuple: (condition `type`, blocked status as the `bool` `upsert_condition`
/// takes, `reason`, the writer). Rows marked `upsert_gate` are written FROM the
/// registry const and are re-derived below; the two dynamic writers upsert both
/// polarities from computed state, so they name the test that pins them.
const GATE_WRITERS: &[(&str, bool, &str, &str)] = &[
    // `snapshot::refuse_privileged_mover` + `restore::run_restore_mover`, both via
    // io::upsert_gate(&PRIVILEGED_MOVER_GATE, …).
    (
        crate::consts::MOVER_PERMITTED_CONDITION,
        false,
        crate::consts::PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
        "snapshot::refuse_privileged_mover + restore::run_restore_mover (upsert_gate)",
    ),
    // Same condition, different capability: a `stream` source needs `pods/exec` in
    // the workload namespace, which requires its own namespace opt-in annotation.
    // Its own reason so an admin is pointed at the right annotation. BOTH sides
    // stamp it — a `stream` backup source and a `streamExec` restore target each
    // exec into a workload pod — so both are named here: a row crediting only the
    // backup writer reads as "restores are not gated", and the next person to
    // touch the restore gate has no reason to look at this table.
    (
        crate::consts::MOVER_PERMITTED_CONDITION,
        false,
        crate::consts::STREAM_EXEC_NOT_PERMITTED_REASON,
        "snapshot::refuse_stream_exec + restore::run_restore_mover stream-exec gate (upsert_gate)",
    ),
    // The `Error::MissingDependency` credential arm in `snapshot::resolve_launch_creds`
    // and `restore::run_restore_mover`, via
    // io::upsert_gate(&MISSING_CREDENTIALS_GATE, …).
    (
        crate::consts::CREDENTIALS_AVAILABLE_CONDITION,
        false,
        crate::consts::MISSING_CREDENTIALS_REASON,
        "snapshot::resolve_launch_creds + restore::run_restore_mover creds arm (upsert_gate)",
    ),
    // The `Error::MissingDependency` arm around `io::ensure_mover_identity` in
    // both reconcilers, via io::upsert_gate(&MISSING_SERVICE_ACCOUNT_GATE, …).
    (
        crate::consts::CREDENTIALS_AVAILABLE_CONDITION,
        false,
        crate::consts::MISSING_SERVICE_ACCOUNT_REASON,
        "snapshot::ensure_launch_identity + restore::run_restore_mover SA arm (upsert_gate)",
    ),
    // The `Error::MissingCaBundle` arm around repo resolution in both
    // reconcilers (snapshot::resolve_launch_recipe +
    // restore::run_restore_mover's resolve_restore_repository), via
    // io::upsert_gate(&MISSING_CA_BUNDLE_GATE, …).
    (
        crate::consts::CREDENTIALS_AVAILABLE_CONDITION,
        false,
        crate::consts::MISSING_CA_BUNDLE_REASON,
        "snapshot::resolve_launch_recipe + restore::run_restore_mover CA-bundle arm (upsert_gate)",
    ),
    // `snapshot::hold_deletion`, via io::upsert_gate(&DELETION_HELD_GATE, …).
    (
        crate::consts::DELETION_HELD_CONDITION,
        true,
        crate::consts::MASS_DELETION_BREAKER_REASON,
        "snapshot::hold_deletion (upsert_gate)",
    ),
    // `snapshot::hold_undeleted`, via io::upsert_gate(gate, …); the gate is chosen
    // by `snapshot::KeepReason::gate`, one row per reason a kopia server's snapshot is kept.
    (
        kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
        false,
        kopiur_api::consts::KOPIA_SERVER_REFUSED_DELETE_REASON,
        "snapshot::hold_undeleted (upsert_gate)",
    ),
    (
        kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
        false,
        kopiur_api::consts::KOPIA_SNAPSHOT_NOT_VISIBLE_REASON,
        "snapshot::hold_undeleted (upsert_gate)",
    ),
    (
        kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
        false,
        kopiur_api::consts::REPOSITORY_REFUSED_BY_SERVER_REASON,
        "snapshot::hold_undeleted (upsert_gate)",
    ),
    (
        kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
        false,
        kopiur_api::consts::SNAPSHOT_REPOSITORY_UNKNOWN_REASON,
        "snapshot::hold_undeleted (upsert_gate)",
    ),
    (
        kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION,
        false,
        crate::consts::REPOSITORY_READ_ONLY_REASON,
        "snapshot::hold_undeleted (upsert_gate)",
    ),
    // `snapshot::plan::repo_mass_deletion_condition` (held arm) folded into the
    // repository status write. Both polarities are computed, so it keeps its own
    // `upsert_condition`; its reason is pinned by
    // `snapshot::tests::repo_mass_deletion_condition_held_at_or_above_threshold`.
    (
        crate::consts::MASS_DELETION_HELD_CONDITION,
        true,
        crate::consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON,
        "snapshot::plan::repo_mass_deletion_condition (computed polarity)",
    ),
    // `snapshot::refuse_read_only_repository`, via
    // io::upsert_gate(&REPOSITORY_READ_ONLY_GATE, …).
    (
        crate::consts::REPOSITORY_WRITABLE_CONDITION,
        false,
        crate::consts::REPOSITORY_READ_ONLY_REASON,
        "snapshot::refuse_read_only_repository (upsert_gate)",
    ),
    // `snapshot_schedule::schedule_ready_status`, which upserts the runnable
    // gate either way so it CLEARS; pinned by
    // `snapshot_schedule::tests::the_runnable_gate_is_set_and_cleared_from_the_same_fact`.
    (
        crate::consts::SCHEDULE_RUNNABLE_CONDITION,
        false,
        crate::consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
        "snapshot_schedule::schedule_ready_status (computed polarity)",
    ),
    // `snapshot_schedule::schedule_ready_status` (fire passes), which asserts
    // BOTH polarities so a slot that mints fully clears the gate. Promoted into
    // the registry by the #368 M10 gates/doctor checklist.
    (
        crate::consts::SCHEDULE_FANOUT_CAPPED_CONDITION,
        true,
        crate::consts::FANOUT_TOO_LARGE_REASON,
        "snapshot_schedule::schedule_ready_status fan-out cap (computed polarity)",
    ),
    // `snapshot_policy::policy_ready_conditions`, via
    // io::upsert_gate(&POLICY_REPOSITORY_NOT_READY_GATE, …) on the not-ready
    // side; the all-ready side clears it (True) when present.
    (
        crate::consts::REPOSITORIES_READY_CONDITION,
        false,
        crate::consts::REPOSITORY_NOT_READY_REASON,
        "snapshot_policy::policy_ready_conditions (upsert_gate)",
    ),
    // `snapshot::handle_missing_source_pvc`, which folds the gate into the
    // park/Failed status write (`snapshot_ready_status_with_condition` carries
    // the row's exact type/polarity/reason); the successful-resolution path
    // clears it (True) only when the condition already exists. Pinned by
    // `snapshot::tests::missing_source_pvc_status_write_matches_the_gate_row`.
    (
        crate::consts::SOURCE_PVC_AVAILABLE_CONDITION,
        false,
        crate::consts::SOURCE_PVC_MISSING_REASON,
        "snapshot::handle_missing_source_pvc (computed polarity)",
    ),
    // The #464 live-pod inherit hold, written by ONE generic helper
    // (`io::park_on_inherit_source_missing`, via
    // io::upsert_gate(&INHERIT_SOURCE_MISSING_GATE, ...)) from two call sites:
    // `snapshot::resolve_launch_mover`'s and `restore::run_restore_mover`'s
    // `Error::InheritSourceMissing` arms around `resolve_mover_security_contexts`.
    // A BOTH-polarity writer: the same two reconcilers clear it to `True`
    // (`io::heal_inherit_source_missing`, reason `InheritSourceResolved`) once
    // resolution succeeds, because the object that was parked is the object that
    // then goes `Running` — and `doctor` suppresses a stale gate only on a
    // TERMINAL phase. Pinned by `inherit_source_heal_conditions_*` for the flip itself, and
    // by `snapshot::tests::the_inherit_heal_survives_the_rest_of_the_launch_pass` /
    // `restore::tests::the_fanout_status_body_preserves_a_healed_inherit_hold` for the half
    // that decides whether it STICKS: every conditions writer that can follow the heal in
    // the same pass seeds from `io::live_conditions`, not the reconcile-start copy.
    (
        kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION,
        false,
        kopiur_api::consts::INHERIT_SOURCE_MISSING_REASON,
        "snapshot::resolve_launch_mover + restore::run_restore_mover inherit-source arm, via \
         io::park_on_inherit_source_missing (upsert_gate)",
    ),
    // `restore::park_on_missing_referent` via
    // io::upsert_gate(&RESTORE_REFERENT_MISSING_GATE, ...) — the tri-state
    // readiness gate's `Undetermined` arm (#393); cleared (True, reason
    // `RestoreReferentFound`) by `restore::proceed_past_gate` /
    // `plan::cleared_referent_conditions` once the referent exists.
    (
        crate::consts::RESTORE_REFERENT_AVAILABLE_CONDITION,
        false,
        crate::consts::RESTORE_REFERENT_MISSING_REASON,
        "restore::park_on_missing_referent",
    ),
    // `repository::status::park_on_seed_source` (one generic writer for
    // Repository and ClusterRepository), via
    // io::upsert_gate(&SEED_SOURCE_NOT_READY_GATE, ...); cleared by
    // finalize_bootstrap's `Seeded=True` fold once the seed runs.
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::WAITING_FOR_SEED_SOURCE_REASON,
        "repository::status::park_on_seed_source, both repository kinds (upsert_gate)",
    ),
    // The SAME park writer, reached with the OTHER park gate: a
    // migrate-mode seed whose local and source backends disagree on workload
    // identity (`repo_seed::arm_migrate_seed`'s `validate_replication_auth`
    // arm). The gate row rides `SeedArming::Park`, so the reason is chosen
    // where the problem is diagnosed, not at the writer.
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::SEED_SOURCE_AUTH_CONFLICT_REASON,
        "repository::status::park_on_seed_source, both repository kinds, armed by \
         repo_seed::arm_migrate_seed (upsert_gate)",
    ),
    // `repository::status::write_seeding_condition` (one generic writer for
    // both repository kinds), via
    // io::upsert_gate(&SEEDING_GATE, ...) while the seeding Job is in flight;
    // cleared by the same `Seeded=True` fold.
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::SEEDING_REASON,
        "repository::status::write_seeding_condition, both repository kinds (upsert_gate)",
    ),
    // The five `Seeded=False` FAILURE reasons, all folded by
    // `repository::bootstrap::failure::finalize_bootstrap_failure` (both
    // repository kinds) from
    // `BootstrapFailure::seed_reason()`. One writer, five rows: the reason is
    // computed from the typed failure, so the fold keeps its own
    // `upsert_condition` rather than naming a row.
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::SEED_SOURCE_NOT_FOUND_REASON,
        "repository::bootstrap::failure::finalize_bootstrap_failure seed fold (computed reason)",
    ),
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::SEED_SOURCE_EMPTY_REASON,
        "repository::bootstrap::failure::finalize_bootstrap_failure seed fold (computed reason)",
    ),
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::SEED_INCOMPLETE_REASON,
        "repository::bootstrap::failure::finalize_bootstrap_failure seed fold (computed reason)",
    ),
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::SEED_LEFT_EMPTY_REASON,
        "repository::bootstrap::failure::finalize_bootstrap_failure seed fold (computed reason)",
    ),
    (
        kopiur_api::consts::SEEDED_CONDITION,
        false,
        kopiur_api::consts::SEED_MOVER_TOO_OLD_REASON,
        "repository::bootstrap::failure::finalize_bootstrap_failure seed fold, mover-skew guard \
         (computed reason)",
    ),
];

#[test]
fn every_registered_gate_has_a_writer() {
    use kopiur_api::gates::STRUCTURAL_GATES;
    // Registry → writer: a row doctor watches for that nothing ever stamps.
    for gate in STRUCTURAL_GATES {
        assert!(
            GATE_WRITERS.iter().any(|(condition, blocked, reason, _)| {
                *condition == gate.condition
                    && *blocked == gate.blocked_is_true()
                    && *reason == gate.reason
            }),
            "{gate:?} is registered but no writer is pinned for it — either a reconciler \
             stamps it (add it to GATE_WRITERS) or nothing does (drop the row)"
        );
    }
    // Writer → registry: a gate a reconciler stamps that doctor cannot see.
    for (condition, blocked, reason, writer) in GATE_WRITERS {
        assert!(
            STRUCTURAL_GATES.iter().any(|g| {
                g.condition == *condition && g.blocked_is_true() == *blocked && g.reason == *reason
            }),
            "{writer} writes {condition}={blocked} ({reason}), which is NOT in \
             STRUCTURAL_GATES — kubectl kopiur doctor is blind to it (#359)"
        );
    }
    assert_eq!(
        GATE_WRITERS.len(),
        STRUCTURAL_GATES.len(),
        "one writer entry per registry row"
    );
}
