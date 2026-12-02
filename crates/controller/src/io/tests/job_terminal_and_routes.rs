use super::super::events::{
    BootstrapFailure, BootstrapOutcome, FailureRoute, MoverJobTerminal, SeedFailure,
    bootstrap_outcome, mover_job_terminal,
};
use k8s_openapi::api::batch::v1::{Job, JobCondition, JobStatus};
use kopiur_kopia::KopiaErrorClass;

fn job_with_condition(type_: &str, status: &str, reason: Option<&str>) -> Job {
    Job {
        status: Some(JobStatus {
            conditions: Some(vec![JobCondition {
                type_: type_.into(),
                status: status.into(),
                reason: reason.map(Into::into),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn mover_job_terminal_reads_the_failed_conditions_reason() {
    // #414: a deadline kill is typed apart from every other failure mode.
    assert_eq!(
        mover_job_terminal(&job_with_condition(
            "Failed",
            "True",
            Some("DeadlineExceeded")
        )),
        Some(MoverJobTerminal::Failed {
            deadline_exceeded: true
        })
    );
    // Backoff exhaustion (pod-level crashes) is NOT a deadline kill.
    assert_eq!(
        mover_job_terminal(&job_with_condition(
            "Failed",
            "True",
            Some("BackoffLimitExceeded")
        )),
        Some(MoverJobTerminal::Failed {
            deadline_exceeded: false
        })
    );
    // A reason-less Failed condition falls back to the generic bucket.
    assert_eq!(
        mover_job_terminal(&job_with_condition("Failed", "True", None)),
        Some(MoverJobTerminal::Failed {
            deadline_exceeded: false
        })
    );
    assert_eq!(
        mover_job_terminal(&job_with_condition("Complete", "True", None)),
        Some(MoverJobTerminal::Complete)
    );
    // A False condition is not terminal; no status at all is still running.
    assert_eq!(
        mover_job_terminal(&job_with_condition("Failed", "False", None)),
        None
    );
    assert_eq!(mover_job_terminal(&Job::default()), None);
    // Succeeded-count fallback when conditions aren't populated yet.
    let counted = Job {
        status: Some(JobStatus {
            succeeded: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        mover_job_terminal(&counted),
        Some(MoverJobTerminal::Complete)
    );
}

#[test]
fn deadline_killed_job_is_its_own_bootstrap_failure() {
    // #414: previously this Job produced `JobFailedWithoutResult` and, on
    // the probe path, the "unreachable, the path/mount is missing, or
    // credentials/lock failed" alert — none of which were true for a
    // backend that was merely slow. The message must carry the what (the
    // deadline kill and the real limit), the why (cold-cache connect
    // scales with index blobs), and the fix (raise the deadline; run
    // maintenance).
    let out = bootstrap_outcome(
        None,
        MoverJobTerminal::Failed {
            deadline_exceeded: true,
        },
        "repo-discovery",
        false,
        300,
    );
    let failure = match out {
        BootstrapOutcome::Failed(f) => f,
        _ => panic!("expected a Failed outcome"),
    };
    assert!(matches!(
        failure,
        BootstrapFailure::JobDeadlineExceeded { ref job_name, deadline_secs: 300 }
            if job_name == "repo-discovery"
    ));
    assert_eq!(
        failure.reason(),
        crate::consts::BOOTSTRAP_DEADLINE_EXCEEDED_REASON
    );
    assert_ne!(failure.reason(), crate::consts::BOOTSTRAP_JOB_FAILED_REASON);
    let msg = failure.condition_message();
    assert!(msg.contains("activeDeadlineSeconds"), "{msg}");
    assert!(msg.contains("(300s)"), "{msg}");
    assert!(
        msg.contains("spec.bootstrap.failurePolicy.activeDeadlineSeconds"),
        "{msg}"
    );
    assert!(msg.contains("maintenance"), "{msg}");
    assert!(msg.contains("progressively longer deadline"), "{msg}");

    // A mover-written result always outranks the Job's infrastructure
    // verdict: a deadline-killed Job that still managed to persist a
    // typed failure keeps that classification.
    let mut with_result = kopiur_mover::bootstrap::BootstrapResult::not_initialized();
    with_result.success = false;
    match bootstrap_outcome(
        Some(with_result),
        MoverJobTerminal::Failed {
            deadline_exceeded: true,
        },
        "repo-discovery",
        false,
        300,
    ) {
        BootstrapOutcome::Failed(BootstrapFailure::RepositoryNotInitialized) => {}
        _ => panic!("a persisted result must outrank the Job's deadline verdict"),
    }
}

/// Every `BootstrapFailure` variant × bootstrapped ∈ {true, false} → its
/// retry route, in the ONE place precedence is decided (#415: the outage
/// sensor is checked first so it can never be shadowed into the
/// sensor-less recycle arm; the seed carve-out keeps the documented
/// flat/prompt DR retry cadence out of the exponential backoff).
#[test]
fn failure_route_truth_table() {
    let backend = |class| BootstrapFailure::Backend {
        class,
        message: "m".into(),
    };
    let seed = BootstrapFailure::Seed {
        failure: SeedFailure::SourceNotFound,
        message: "m".into(),
    };
    let no_result = BootstrapFailure::JobFailedWithoutResult {
        job_name: "j".into(),
    };
    let deadline = BootstrapFailure::JobDeadlineExceeded {
        job_name: "j".into(),
        deadline_secs: 120,
    };
    for bootstrapped in [false, true] {
        // A backend outage feeds the sensor only once bootstrapped.
        assert_eq!(
            backend(KopiaErrorClass::RepositoryUnavailable).route(bootstrapped),
            if bootstrapped {
                FailureRoute::OutageSensor
            } else {
                FailureRoute::Terminal
            }
        );
        // Non-outage backend verdicts park terminal either way.
        assert_eq!(
            backend(KopiaErrorClass::AuthFailure).route(bootstrapped),
            FailureRoute::Terminal
        );
        // Result-less infrastructure failures recycle (with backoff, #415).
        assert_eq!(no_result.route(bootstrapped), FailureRoute::Recycle);
        // A deadline kill feeds the outage sensor once bootstrapped
        // (#414: streak/backoff/breaker + deadline escalation see it);
        // a never-bootstrapped repo keeps the plain recycle route.
        assert_eq!(
            deadline.route(bootstrapped),
            if bootstrapped {
                FailureRoute::OutageSensor
            } else {
                FailureRoute::Recycle
            }
        );
        // Seed failures keep their own PROMPT retry route.
        assert_eq!(seed.route(bootstrapped), FailureRoute::SeedRetry);
        // The rest are terminal verdicts.
        assert_eq!(
            BootstrapFailure::RepositoryNotInitialized.route(bootstrapped),
            FailureRoute::Terminal
        );
        assert_eq!(
            BootstrapFailure::SeedMoverTooOld.route(bootstrapped),
            FailureRoute::Terminal
        );
        assert_eq!(
            BootstrapFailure::InternalInconsistency {
                message: "m".into()
            }
            .route(bootstrapped),
            FailureRoute::Terminal
        );
    }
}
