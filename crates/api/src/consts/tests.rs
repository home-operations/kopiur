use super::*;

#[test]
fn api_version_is_group_slash_version() {
    // The duplicated literal must never drift from the canonical pair.
    assert_eq!(API_VERSION, format!("{}/{}", crate::GROUP, crate::VERSION));
}

#[test]
fn well_known_strings_are_group_prefixed() {
    // Finalizers/labels/annotations on the kopiur API surface live under the
    // API group domain; a typo'd prefix would silently break selectors.
    for s in [
        SNAPSHOT_CLEANUP_FINALIZER,
        SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
        ORIGIN_LABEL,
        SNAPSHOT_ID_LABEL,
        REPOSITORY_UID_LABEL,
        CONFIG_LABEL,
        REPLICATION_LABEL,
        SCHEDULE_LABEL,
        SNAPSHOT_REPLICATION_LABEL,
        GROUP_LABEL,
        OP_LABEL,
        SESSION_LABEL,
        SESSION_REPO_LABEL,
        SESSION_CREDS_LABEL,
        SESSION_SNAPSHOT_ANNOTATION,
        SESSION_CREDS_REFUSED_ANNOTATION,
        RUN_REQUESTED_ANNOTATION,
        RUN_MODE_ANNOTATION,
        ALLOW_IDENTITY_CHANGE_ANNOTATION,
        PRUNED_BY_ANNOTATION,
        ALLOW_MASS_DELETION_ANNOTATION,
        ALLOW_REINITIALIZE_ANNOTATION,
        PRIVILEGED_MOVERS_ANNOTATION,
        CATALOG_SCAN_REQUESTED_ANNOTATION,
        CACHE_RESET_REQUESTED_ANNOTATION,
        SLOT_ANNOTATION,
        TRIGGER_TOKEN_ANNOTATION,
        REPO_POOL_LABEL,
        VERIFY_POOL_LABEL,
    ] {
        assert!(s.starts_with(crate::GROUP), "{s} must be group-prefixed");
    }
}

#[test]
fn effective_max_concurrent_jobs_truth_table() {
    use crate::common::ConcurrencySpec;

    let cap = |n: Option<u32>| {
        effective_max_concurrent_jobs(Some(&ConcurrencySpec {
            max_concurrent_jobs: n,
            max_concurrent_delete_jobs: None,
            max_concurrent_verify_jobs: None,
        }))
        .map(|v| v.get())
    };

    // All three spellings of "unlimited" collapse to the same `None`: no
    // `concurrency` block, a block with no field, and an explicit `0`.
    assert_eq!(effective_max_concurrent_jobs(None), None);
    assert_eq!(cap(None), None);
    assert_eq!(cap(Some(0)), None);

    // A positive value is the cap, verbatim — 1 (fully serialized) included.
    assert_eq!(cap(Some(1)), Some(1));
    assert_eq!(cap(Some(4)), Some(4));
    assert_eq!(cap(Some(1000)), Some(1000));
    assert_eq!(cap(Some(u32::MAX)), Some(u32::MAX as usize));
}

#[test]
fn the_slot_condition_is_deliberately_not_a_structural_gate() {
    // A parked-for-a-slot run self-heals as the pool drains, so registering it
    // would make `doctor` cry wedge over a merely busy repository — the inverse
    // of the false-green defect the registry exists for. Pinned so a later
    // "every condition should be a gate" tidy-up has to read the reasoning.
    assert!(
        !crate::gates::STRUCTURAL_GATES
            .iter()
            .any(|g| g.condition == REPOSITORY_SLOT_AVAILABLE_CONDITION),
        "RepositorySlotAvailable must not be a structural gate: it self-heals"
    );
}

#[test]
fn the_verification_queued_condition_is_deliberately_not_a_structural_gate() {
    // Same reasoning as `RepositorySlotAvailable`: a verify waiting for a slot
    // under `maxConcurrentVerifyJobs` (#892) is admitted as soon as a running
    // verify finishes, with no human action.
    assert!(
        !crate::gates::STRUCTURAL_GATES
            .iter()
            .any(|g| g.condition == VERIFICATION_QUEUED_CONDITION),
        "VerificationQueued must not be a structural gate: it self-heals"
    );
    // And it is not the mover-owned `Verified` condition it sits beside.
    assert_ne!(VERIFICATION_QUEUED_CONDITION, "Verified");
}

#[test]
fn the_legacy_server_cleanup_condition_is_deliberately_not_a_structural_gate() {
    // It blocks no backup, restore or maintenance: only the cleanup of web-UI
    // server objects left under pre-#887 names (#887 final review). A
    // structural gate is a park of WORK that `doctor` reports as blocked.
    assert!(
        !crate::gates::STRUCTURAL_GATES
            .iter()
            .any(|g| g.condition == LEGACY_SERVER_OBJECTS_REAPED_CONDITION),
        "LegacyServerObjectsReaped must not be a structural gate"
    );
    assert_ne!(
        LEGACY_SERVER_REAP_FAILED_REASON, LEGACY_SERVER_OBJECTS_REAPED_REASON,
        "the two polarities carry different reasons"
    );
}
