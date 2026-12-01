use super::*;

// --- failurePolicy positivity ---

#[test]
fn failure_policy_rejects_non_positive_and_negative_fields() {
    let bad_deadline = FailurePolicy {
        active_deadline_seconds: Some(0),
        ..Default::default()
    };
    assert!(validate_failure_policy(&bad_deadline, "Snapshot").is_err());

    let bad_grace = FailurePolicy {
        pod_startup_deadline_seconds: Some(-5),
        ..Default::default()
    };
    assert!(validate_failure_policy(&bad_grace, "Snapshot").is_err());

    let bad_backoff = FailurePolicy {
        backoff_limit: Some(-1),
        ..Default::default()
    };
    assert!(validate_failure_policy(&bad_backoff, "Snapshot").is_err());

    let good = FailurePolicy {
        backoff_limit: Some(2),
        active_deadline_seconds: Some(7200),
        pod_startup_deadline_seconds: Some(300),
    };
    assert!(validate_failure_policy(&good, "Snapshot").is_ok());
    // backoffLimit: 0 (no retries) is valid.
    assert!(
        validate_failure_policy(
            &FailurePolicy {
                backoff_limit: Some(0),
                ..Default::default()
            },
            "Snapshot"
        )
        .is_ok()
    );
}

#[test]
fn repository_health_rejects_negative_threshold_but_allows_zero() {
    // Negative is nonsensical → rejected with an actionable message.
    let bad = RepositoryHealthSpec {
        index_blob_warn_threshold: Some(-1),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&bad), "Repository").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("indexBlobWarnThreshold"),
        "names the field: {msg}"
    );
    assert!(msg.contains(">= 0"), "explains the constraint: {msg}");

    // 0 (disable sentinel) and a positive threshold are valid; absent is valid.
    assert!(
        validate_repository_health(
            Some(&RepositoryHealthSpec {
                index_blob_warn_threshold: Some(0),
                ..Default::default()
            }),
            "Repository"
        )
        .is_ok()
    );
    assert!(
        validate_repository_health(
            Some(&RepositoryHealthSpec {
                index_blob_warn_threshold: Some(2000),
                ..Default::default()
            }),
            "ClusterRepository"
        )
        .is_ok()
    );
    assert!(validate_repository_health(None, "Repository").is_ok());
}

#[test]
fn repository_health_probe_interval_and_threshold_are_validated() {
    use crate::repository::RepositoryHealthProbeSpec;

    // Unparseable interval → rejected, names the field.
    let bad = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            interval: Some("every-hour".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&bad), "Repository").unwrap_err();
    assert!(err.to_string().contains("health.probe.interval"), "{err}");

    // Below the 30s floor → rejected.
    let too_fast = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            interval: Some("5s".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&too_fast), "ClusterRepository").unwrap_err();
    assert!(err.to_string().contains("30s minimum"), "{err}");

    // failureThreshold < 1 → rejected.
    let bad_threshold = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            failure_threshold: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = validate_repository_health(Some(&bad_threshold), "Repository").unwrap_err();
    assert!(err.to_string().contains("failureThreshold"), "{err}");

    // Valid probe (or omitted interval/threshold) is accepted.
    let ok = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec {
            enabled: Some(true),
            interval: Some("30s".to_string()),
            failure_threshold: Some(3),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(validate_repository_health(Some(&ok), "Repository").is_ok());
}
