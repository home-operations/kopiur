use super::*;

#[test]
fn ack_command_uses_namespaced_verb_for_a_repository() {
    use kopiur_api::common::RepositoryKind;
    let cmd = mass_deletion_ack_command(
        &rref(RepositoryKind::Repository, "nas", Some("backups")),
        "2026-01-02T03:04:05Z",
    );
    assert_eq!(
        cmd,
        "kubectl -n backups annotate repository/nas \
         kopiur.home-operations.com/allow-mass-deletion=\"2026-01-02T03:04:05Z\" --overwrite"
    );
}

#[test]
fn ack_command_uses_cluster_verb_and_no_namespace_for_a_cluster_repository() {
    use kopiur_api::common::RepositoryKind;
    let cmd = mass_deletion_ack_command(
        &rref(RepositoryKind::ClusterRepository, "shared", None),
        "2026-01-02T03:04:05Z",
    );
    assert_eq!(
        cmd,
        "kubectl annotate clusterrepository/shared \
         kopiur.home-operations.com/allow-mass-deletion=\"2026-01-02T03:04:05Z\" --overwrite"
    );
}

#[test]
fn hold_message_carries_counts_repo_ack_command_and_escape_hatch() {
    use kopiur_api::common::RepositoryKind;
    let msg = mass_deletion_hold_message(
        &rref(RepositoryKind::Repository, "nas", Some("backups")),
        12,
        10,
        "2026-01-02T03:04:05Z",
    );
    assert!(msg.contains("12 pending"), "count: {msg}");
    assert!(msg.contains("threshold of 10"), "threshold: {msg}");
    assert!(msg.contains("Repository `nas`"), "repo: {msg}");
    assert!(
        msg.contains("kubectl -n backups annotate repository/nas"),
        "ack command: {msg}"
    );
    assert!(msg.contains("2026-01-02T03:04:05Z"), "ack value: {msg}");
    assert!(
        msg.contains(SKIP_SNAPSHOT_CLEANUP_ANNOTATION),
        "escape hatch: {msg}"
    );
}

// -- schedule_cascade_retained_message (RetainSnapshotOnScheduleDelete executor) --

#[test]
fn schedule_cascade_retained_message_names_cr_and_opt_in() {
    let msg = schedule_cascade_retained_message("backups", "nightly-1");
    assert!(msg.contains("backups/nightly-1"), "cr name: {msg}");
    assert!(msg.contains("was kept"), "states retained: {msg}");
    assert!(
        msg.contains("spec.deletion.onScheduleDelete: Delete"),
        "names the opt-in: {msg}"
    );
}

#[test]
fn schedule_cascade_retained_message_does_not_promise_a_refresh_interval() {
    // Regression: the message used to promise rediscovery "within the
    // repository's catalog refresh interval", which is misleading now that
    // periodicRefresh defaults off — nothing runs on a timer unless the user
    // opted in. The real triggers are a catalog scan (bootstrap, spec change,
    // or a recreated policy's scan request), followed by default auto-adoption.
    let msg = schedule_cascade_retained_message("backups", "nightly-1");
    assert!(
        !msg.contains("within the repository's catalog refresh interval"),
        "must not promise a timer-driven refresh: {msg}"
    );
    assert!(
        msg.contains("next catalog scan"),
        "names the real trigger: {msg}"
    );
    assert!(
        msg.contains("auto-adopted"),
        "states the post-rediscovery outcome: {msg}"
    );
}

// -- policy_cascade_retained_message (RetainSnapshotOnPolicyDelete executor) --

#[test]
fn policy_cascade_retained_message_names_cr_retained_state_and_opt_in() {
    let msg = policy_cascade_retained_message("backups", "nightly-1", true);
    assert!(msg.contains("backups/nightly-1"), "cr name: {msg}");
    assert!(
        msg.contains("kept in the repository"),
        "states retained: {msg}"
    );
    assert!(
        msg.contains("rediscoverable/adoptable"),
        "states rediscoverable: {msg}"
    );
    assert!(
        msg.contains("spec.deletion.onPolicyDelete: Delete"),
        "names the opt-in: {msg}"
    );
}

#[test]
fn policy_cascade_retained_message_cancelled_mid_flight_names_no_completed_snapshot() {
    // A live child cascaded before its mover Job ever finished: there is no
    // kopia snapshot to "retain" — the message must say so, not lie about a
    // snapshot that never existed.
    let msg = policy_cascade_retained_message("backups", "nightly-2", false);
    assert!(
        msg.contains("never completed") && msg.contains("cancelled mid-flight"),
        "states not-completed: {msg}"
    );
    assert!(!msg.contains("kept in the repository"), "{msg}");
    assert!(
        msg.contains("rediscoverable/adoptable"),
        "still states rediscoverable: {msg}"
    );
    assert!(
        msg.contains("spec.deletion.onPolicyDelete: Delete"),
        "still names the opt-in: {msg}"
    );
}

// -- repo_mass_deletion_condition (repo-side, both kinds) ------------------

#[test]
fn repo_mass_deletion_condition_held_at_or_above_threshold() {
    use kopiur_api::common::RepositoryKind;
    let held = repo_mass_deletion_condition(
        &rref(RepositoryKind::Repository, "nas", Some("backups")),
        10,
        10,
        Some("2026-01-02T03:04:05Z"),
    );
    assert!(held.held);
    assert_eq!(
        held.reason,
        crate::consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON
    );
    assert!(
        held.message
            .contains("kubectl -n backups annotate repository/nas")
    );
}

#[test]
fn repo_mass_deletion_condition_clear_below_threshold_and_when_disabled() {
    use kopiur_api::common::RepositoryKind;
    let repo = rref(RepositoryKind::ClusterRepository, "shared", None);
    let below = repo_mass_deletion_condition(&repo, 9, 10, None);
    assert!(!below.held);
    assert_eq!(
        below.reason,
        crate::consts::MASS_DELETION_BELOW_THRESHOLD_REASON
    );
    // threshold 0 disables the breaker: never held even with a huge count.
    let disabled = repo_mass_deletion_condition(&repo, 1_000, 0, None);
    assert!(!disabled.held);
}

// -- effective_on_schedule_delete ------------------------------------------

#[test]
fn effective_on_schedule_delete_none_is_retain() {
    assert_eq!(
        effective_on_schedule_delete(None),
        ScheduleDeletePolicy::Retain
    );
    assert_eq!(
        effective_on_schedule_delete(Some(ScheduleDeletePolicy::Delete)),
        ScheduleDeletePolicy::Delete
    );
}
