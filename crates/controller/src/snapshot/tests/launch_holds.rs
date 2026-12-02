use super::*;

/// Both repository kinds, as a backup's repository reference (#689 was
/// reported against a `ClusterRepository`; the namespaced kind is the same bug).
fn both_repo_kinds() -> [kopiur_api::common::RepositoryRef; 2] {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    [
        RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: None,
        },
        RepositoryRef {
            kind: RepositoryKind::ClusterRepository,
            name: "shared".into(),
            namespace: None,
        },
    ]
}

#[test]
fn a_suspended_repository_of_either_kind_holds_a_backup_launch() {
    use crate::io::RepositoryAvailability as A;
    for rref in both_repo_kinds() {
        // Available: dispatch.
        assert_eq!(repository_launch_hold(A::Available, &rref, "apps"), None);
        // Not Ready: the pre-#689 park, unchanged.
        let (reason, msg) = repository_launch_hold(A::NotReady, &rref, "apps").expect("held");
        assert_eq!(reason, crate::consts::REPOSITORY_NOT_READY_REASON);
        assert!(msg.contains(&rref.name), "{msg}");
        // Suspended: held under its OWN reason, naming the repository + fix.
        let (reason, msg) = repository_launch_hold(A::Suspended, &rref, "apps").expect("held");
        assert_eq!(reason, "RepositorySuspended");
        assert_eq!(reason, crate::consts::REPOSITORY_SUSPENDED_REASON);
        assert!(msg.contains(&rref.name), "{msg}");
        assert!(msg.contains("spec.suspend: false"), "{msg}");
    }
}

/// End to end through the pure decision: a `ClusterRepository` that is
/// `suspend: true` while its phase still reads `Ready` (exactly #689) must
/// hold the backup — the old phase-only gate let it through.
#[test]
fn a_ready_but_suspended_cluster_repository_holds_the_backup() {
    let rref = &both_repo_kinds()[1];
    let availability = crate::io::RepositoryAvailability::decide(true, true);
    let (reason, _) = repository_launch_hold(availability, rref, "apps").expect("must hold");
    assert_eq!(reason, crate::consts::REPOSITORY_SUSPENDED_REASON);
}

/// #695: a VolumeSnapshot still becoming readyToUse INSIDE the staging deadline
/// is an expected wait, so its Event is `Normal`, reason = the wait's condition
/// reason — never the `Warning` "missing dependency" it used to be, which
/// doctor's recent-warnings check then flagged on healthy runs.
#[test]
fn an_in_deadline_staging_wait_is_a_normal_event_named_by_its_wait_reason() {
    for reason in [
        crate::consts::STAGING_WAITING_REASON,
        crate::consts::GROUP_STAGING_WAITING_REASON,
    ] {
        let event = staging_wait_event(
            reason,
            "waiting for VolumeSnapshot `ns/vs` to become readyToUse",
        );
        assert_eq!(event.type_, EventType::Normal, "{reason}");
        assert_eq!(event.reason, reason);
        assert_ne!(event.reason, crate::consts::MISSING_DEPENDENCY_REASON);
        assert!(
            event
                .note
                .as_deref()
                .is_some_and(|n| n.contains("readyToUse"))
        );
    }
}

/// Moving the wait off the error path must not slow it down: it polls on the
/// same jittered transient cadence `error_policy` used for it.
#[test]
fn an_in_deadline_staging_wait_polls_on_the_transient_cadence() {
    let d = staging_wait_requeue("media", "nightly-1");
    assert_eq!(
        d,
        crate::error::jittered_transient_requeue("Snapshot", Some("media"), "nightly-1")
    );
    assert!(d >= crate::error::TRANSIENT_BACKOFF && d < 2 * crate::error::TRANSIENT_BACKOFF);
}

/// Ratchet for #695: the `StagingOutcome::Waiting` arm of the reconciler must
/// not return an `Err` — every `Err` goes through `error_policy`, which
/// publishes a `Warning` Event, and an in-deadline wait is not a failure. The
/// arm dispatches to `stage_waiting`, whose whole body is checked.
#[test]
fn the_staging_wait_arm_never_takes_the_error_path() {
    let src = include_str!("../launch_staging.rs");
    let arm_start = src
        .find("io::StagingOutcome::Waiting {")
        .expect("the reconciler matches StagingOutcome::Waiting");
    let arm_end = arm_start
        + src[arm_start..]
            .find("io::StagingOutcome::Failed {")
            .expect("the Failed arm follows the Waiting arm");
    let arm = &src[arm_start..arm_end];
    assert!(
        arm.contains("stage_waiting("),
        "the Waiting arm dispatches to `stage_waiting`:\n{arm}"
    );
    let start = src
        .find("async fn stage_waiting(")
        .expect("the Waiting arm's handler");
    let end = start + src[start..].find("\n}\n").expect("the handler ends");
    let body = &src[start..end];
    for text in [arm, body] {
        assert!(
            !text.contains("Err(Error") && !text.contains("Error::"),
            "the in-deadline staging wait must requeue with Ok(..), not an Err that \
             error_policy turns into a Warning Event:\n{text}"
        );
    }
}
