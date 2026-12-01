use super::*;

fn job_with_status(status: Option<k8s_openapi::api::batch::v1::JobStatus>) -> Job {
    Job {
        status,
        ..Default::default()
    }
}

fn job_condition(type_: &str, status: &str) -> k8s_openapi::api::batch::v1::JobCondition {
    k8s_openapi::api::batch::v1::JobCondition {
        type_: type_.to_string(),
        status: status.to_string(),
        ..Default::default()
    }
}

// #103: the mover stamps `Succeeded` before its Job is terminal, so the
// SucceededSteadyState reap must wait until the Job is Complete/Failed/gone.
#[test]
fn staged_teardown_waits_for_a_still_running_job() {
    use k8s_openapi::api::batch::v1::JobStatus;
    let running = job_with_status(Some(JobStatus {
        active: Some(1),
        ..Default::default()
    }));
    assert!(
        !staged_teardown_ready(Some(&running)),
        "must not reap while the mover Job is still Active (#103)"
    );
    // No status at all is also non-terminal.
    assert!(!staged_teardown_ready(Some(&job_with_status(None))));
}

#[test]
fn staged_teardown_proceeds_on_terminal_or_absent_job() {
    use k8s_openapi::api::batch::v1::JobStatus;
    let complete = job_with_status(Some(JobStatus {
        conditions: Some(vec![job_condition("Complete", "True")]),
        succeeded: Some(1),
        ..Default::default()
    }));
    let failed = job_with_status(Some(JobStatus {
        conditions: Some(vec![job_condition("Failed", "True")]),
        ..Default::default()
    }));
    assert!(staged_teardown_ready(Some(&complete)), "Complete → reap");
    assert!(staged_teardown_ready(Some(&failed)), "Failed → reap");
    // TTL-reaped, or a discovered Snapshot that never owned a Job.
    assert!(staged_teardown_ready(None), "absent Job → reap");
}

// #784: a `Retry` from the staged-source cleanup must reach the requeue of
// every arm that used to drop it, and must change nothing when there is none.
#[test]
fn a_stage_retry_replaces_the_arms_action_and_a_complete_cleanup_keeps_it() {
    for action in [
        Action::await_change(),
        Action::requeue(Duration::from_secs(120)),
    ] {
        assert_eq!(
            with_stage_retry(action.clone(), io::StageCleanup::Complete),
            action
        );
        assert_eq!(
            with_stage_retry(action, io::StageCleanup::Retry),
            Action::requeue(STAGE_CLEANUP_RETRY)
        );
    }
}

// #784: a Snapshot deleted mid-run still has a live in-namespace Job, which
// replaces the pod the cleanup deletes. Only that Job is deleted: a finished
// one starts nothing, and one this Snapshot does not own is not ours to touch.
#[test]
fn only_a_live_job_of_this_snapshot_is_deleted_before_the_stage_cleanup() {
    use k8s_openapi::api::batch::v1::JobStatus;
    let owned_by = |uid: &str, status: Option<JobStatus>| {
        let mut job = job_with_status(status);
        job.metadata.owner_references = Some(vec![OwnerReference {
            kind: "Snapshot".into(),
            name: "nightly".into(),
            uid: uid.into(),
            ..Default::default()
        }]);
        job
    };
    let running = Some(JobStatus {
        active: Some(1),
        ..Default::default()
    });
    assert_eq!(staged_job_step(None, "uid-1"), StagedJobStep::Settled);
    assert_eq!(
        staged_job_step(Some(&owned_by("uid-1", running.clone())), "uid-1"),
        StagedJobStep::Delete
    );
    assert_eq!(
        staged_job_step(Some(&owned_by("uid-1", None)), "uid-1"),
        StagedJobStep::Delete,
        "a Job with no status yet is live"
    );
    assert_eq!(
        staged_job_step(Some(&owned_by("uid-2", running.clone())), "uid-1"),
        StagedJobStep::Leave
    );
    assert_eq!(
        staged_job_step(Some(&job_with_status(running)), "uid-1"),
        StagedJobStep::Leave,
        "no owner reference is not ours"
    );
    for terminal in ["Complete", "Failed"] {
        let finished = owned_by(
            "uid-1",
            Some(JobStatus {
                conditions: Some(vec![job_condition(terminal, "True")]),
                ..Default::default()
            }),
        );
        assert_eq!(
            staged_job_step(Some(&finished), "uid-1"),
            StagedJobStep::Settled,
            "{terminal}"
        );
    }
}

// The pin-Job lookup gate: never-pinned Snapshots (the overwhelmingly common
// case) skip the per-heartbeat GET; anything that ever spawned a pin mover —
// including one whose spec.pin was toggled back mid-flight — stays findable
// via the `Pinned` condition upserted before every pin Job is applied.
#[test]
fn pin_job_may_exist_covers_every_marker() {
    fn snap(pin: bool, pinned: Option<bool>, with_condition: bool) -> Snapshot {
        let mut s = dummy_backup();
        s.spec.pin = pin;
        let conditions = if with_condition {
            io::upsert_condition_status(
                &[],
                crate::consts::PINNED_CONDITION,
                "Unknown",
                "PinJobRunning",
                "a SnapshotPin mover Job is applying spec.pin",
                None,
            )
        } else {
            Vec::new()
        };
        s.status = Some(kopiur_api::snapshot::SnapshotStatus {
            pinned,
            conditions,
            ..Default::default()
        });
        s
    }
    assert!(
        !pin_job_may_exist(&snap(false, None, false)),
        "never pinned"
    );
    assert!(pin_job_may_exist(&snap(true, None, false)), "spec.pin set");
    assert!(
        pin_job_may_exist(&snap(false, Some(false), false)),
        "pin recorded"
    );
    assert!(
        pin_job_may_exist(&snap(false, None, true)),
        "mid-flight toggle-back: the spawn-time condition keeps the Job findable"
    );
}

// A FAILED pin Job is kept (as the TTL-based retry-backoff marker) only while
// its direction is still what the decision wants; a stale one is consumed so
// it can't block — or mis-satisfy — a future toggle.
#[test]
fn pin_job_still_wanted_matrix() {
    // Direction matches the pending action → keep as backoff.
    assert!(pin_job_still_wanted(Some(true), PinAction::Pin));
    assert!(pin_job_still_wanted(Some(false), PinAction::Unpin));
    // Direction contradicts the pending action → stale, consume.
    assert!(!pin_job_still_wanted(Some(false), PinAction::Pin));
    assert!(!pin_job_still_wanted(Some(true), PinAction::Unpin));
    // Nothing pending at all → any failed Job is stale.
    assert!(!pin_job_still_wanted(Some(true), PinAction::NoOp));
    assert!(!pin_job_still_wanted(None, PinAction::NoOp));
    // Legacy direction-less Job: assume it was this action's attempt.
    assert!(pin_job_still_wanted(None, PinAction::Pin));
    assert!(pin_job_still_wanted(None, PinAction::Unpin));
}

// A pin Job is consumed by the direction it APPLIED (the annotation), never by
// the currently-desired spec.pin — a stale Job must not satisfy the opposite
// toggle.
#[test]
fn pin_job_target_reads_the_direction_annotation() {
    let mut job = Job::default();
    assert_eq!(pin_job_target(&job), None, "legacy Job: unattributable");
    job.metadata.annotations = Some(std::collections::BTreeMap::from([(
        crate::consts::PIN_TARGET_ANNOTATION.to_string(),
        "true".to_string(),
    )]));
    assert_eq!(pin_job_target(&job), Some(true));
    job.metadata.annotations = Some(std::collections::BTreeMap::from([(
        crate::consts::PIN_TARGET_ANNOTATION.to_string(),
        "false".to_string(),
    )]));
    assert_eq!(pin_job_target(&job), Some(false));
    job.metadata.annotations = Some(std::collections::BTreeMap::from([(
        crate::consts::PIN_TARGET_ANNOTATION.to_string(),
        "garbage".to_string(),
    )]));
    assert_eq!(pin_job_target(&job), None, "unparseable = unattributable");
}

// --- staged_watchdog_budget: the pinned bind budget's three states ---

#[test]
fn staged_watchdog_budget_pins_zero_absent_and_positive() {
    // Explicit 0 = the user's "wait indefinitely".
    assert_eq!(staged_watchdog_budget(Some(0)), None);
    // A positive pin is used verbatim.
    assert_eq!(
        staged_watchdog_budget(Some(90)),
        Some(std::time::Duration::from_secs(90))
    );
    // A legacy stamp without the field (or a nonsense negative) gets the default
    // budget — never an accidental infinite wait.
    assert_eq!(
        staged_watchdog_budget(None),
        Some(crate::consts::DEFAULT_STAGING_TIMEOUT)
    );
    assert_eq!(
        staged_watchdog_budget(Some(-5)),
        Some(crate::consts::DEFAULT_STAGING_TIMEOUT)
    );
}
