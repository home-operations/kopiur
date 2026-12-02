use super::*;
use crate::replication_run::{
    manual_run_request, recorded_running, suspended_manual_run, suspended_report,
};

// --- #380: suspend landing mid-requested-run --------------------------------

/// A `RUN_REQUESTED_ANNOTATION` + a `status.manualRun` in one phase — the
/// exact CR shape the suspend arm reads.
fn repl_requested(phase: kopiur_api::common::ReplicationManualRunPhase) -> RepositoryReplication {
    let mut r = repl_with(
        "0 5 * * *",
        Some(RepositoryReplicationStatus {
            manual_run: Some(kopiur_api::common::ReplicationManualRunStatus {
                requested_at: Some(REQ_RAW.into()),
                phase: Some(phase),
                completed_at: None,
            }),
            ..Default::default()
        }),
    );
    r.spec.suspend = true;
    r.metadata.annotations = Some(std::collections::BTreeMap::from([(
        crate::consts::RUN_REQUESTED_ANNOTATION.to_string(),
        REQ_RAW.to_string(),
    )]));
    r
}

const REQ_RAW: &str = "2026-06-11T12:00:00Z";

/// Suspending a replication whose requested Job is ALREADY RUNNING must not
/// rewrite `manualRun` — the sequence the suspend arm walks, end to end.
///
/// Overwriting `Running` with `Pending` would lie (`Pending` is documented,
/// and reported by `kubectl kopiur replication run --wait`, as "recorded but
/// not started") AND blind the lost-outcome guard, so a Job that TTL-reaps
/// during the suspension would silently RE-RUN after the resume.
#[test]
fn suspending_mid_requested_run_keeps_the_running_phase() {
    use kopiur_api::common::ReplicationManualRunPhase as P;
    let r = repl_requested(P::Running);
    let manual = r.status.as_ref().and_then(|s| s.manual_run.as_ref());

    // What the suspend arm resolves…
    let request = manual_run_request(
        KIND,
        r.metadata.annotations.as_ref(),
        manual,
        "ns",
        &r.name_any(),
    )
    .expect("a well-formed request")
    .expect("Running does not answer the request, so it is still owed");

    // …and what it decides to write: nothing.
    assert_eq!(
        suspended_manual_run(&request, manual, Utc::now()),
        None,
        "an in-flight requested run must survive the suspend untouched"
    );
    // The suspension is still SURFACED — via the Ready reason, which keys
    // on the presence of the request, not on the manualRun write.
    assert_eq!(suspended_report(true).0, "SuspendedWithPendingRun");
}

/// The consequence, as a sequence: Running -> suspend (no write) -> the Job
/// TTL-reaps -> resume. The post-resume reconcile must take the
/// lost-outcome branch, never spawn a second run.
#[test]
fn a_requested_job_reaped_during_a_suspension_is_reported_not_rerun() {
    use kopiur_api::common::ReplicationManualRunPhase as P;
    let r = repl_requested(P::Running);
    let manual = r.status.as_ref().and_then(|s| s.manual_run.as_ref());
    let request = manual_run_request(
        KIND,
        r.metadata.annotations.as_ref(),
        manual,
        "ns",
        &r.name_any(),
    )
    .expect("ok")
    .expect("still owed");
    assert_eq!(suspended_manual_run(&request, manual, Utc::now()), None);

    // Post-resume, with the Job gone: `handle_manual_run` reaches its
    // `None if recorded_running` arm — report lost, do not re-spawn.
    assert!(
        recorded_running(manual, &request),
        "the Running phase is the only evidence a Job ever existed"
    );

    // Had the suspend clobbered it with Pending, that evidence would be
    // gone and the same reconcile would spawn a SECOND run.
    let clobbered = repl_requested(P::Pending);
    assert!(!recorded_running(
        clobbered
            .status
            .as_ref()
            .and_then(|s| s.manual_run.as_ref()),
        &request
    ));
}

/// The ordinary suspend case is unchanged: a request that never launched a
/// Job is recorded `Pending` so it is visible while it waits.
#[test]
fn suspending_before_the_requested_run_starts_records_pending() {
    use kopiur_api::common::ReplicationManualRunPhase as P;
    let mut r = repl_requested(P::Pending);
    r.status = None; // never answered at all
    let request = manual_run_request(
        KIND,
        r.metadata.annotations.as_ref(),
        None,
        "ns",
        &r.name_any(),
    )
    .expect("ok")
    .expect("owed");
    let written = suspended_manual_run(&request, None, Utc::now()).expect("records Pending");
    assert_eq!(written.phase, Some(P::Pending));
    assert_eq!(written.requested_at.as_deref(), Some(REQ_RAW));
}
