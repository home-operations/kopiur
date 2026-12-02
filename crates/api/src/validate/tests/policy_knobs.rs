use super::*;
use crate::error::{ExprError, ScheduleError};

// --- staging validation ---

#[test]
fn backup_config_validates_staging_timeout() {
    // Valid Go-duration timeouts are accepted — including "0" (wait indefinitely).
    for t in ["10m", "1h", "0", "0s"] {
        let ok: SnapshotPolicySpec = crate::testutil::from_yaml(&format!(
            "repository: {{ kind: Repository, name: r }}\n\
             sources: [ {{ pvc: {{ name: data }} }} ]\n\
             staging: {{ timeout: {t:?} }}\n"
        ));
        assert!(
            validate_backup_config(&ok).is_empty(),
            "timeout {t:?} must be accepted: {:?}",
            validate_backup_config(&ok)
        );
    }

    // Absent staging / absent timeout are both fine (runtime default applies).
    let absent: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: {}\n",
    );
    assert!(validate_backup_config(&absent).is_empty());

    // Unparseable timeout → rejected, names the field, message says what/why/fix.
    let bad: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { timeout: every-hour }\n",
    );
    let errs = validate_backup_config(&bad);
    let err = errs
        .iter()
        .find(|e| matches!(
            e, ValidationError::InvalidFieldValue { field, .. } if field == "spec.staging.timeout"
        ))
        .unwrap_or_else(|| panic!("expected spec.staging.timeout rejection, got {errs:?}"));
    let msg = err.to_string();
    assert!(msg.contains("Go-style duration"), "{msg}");
    assert!(msg.contains("default (10m)"), "{msg}");
}

// --- preflight validation ---

#[test]
fn backup_config_validates_preflight() {
    // Valid preflight is accepted.
    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  timeout: 10m\n  checks:\n\
         \x20   - { name: a, expr: \"repository.ready\" }\n\
         \x20   - { name: b, expr: \"maintenance.hasRun\" }\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );

    // Bad timeout → rejected, names the field.
    let bad_to: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  timeout: every-hour\n  checks: [ { name: a, expr: \"repository.ready\" } ]\n",
    );
    assert!(
        validate_backup_config(&bad_to).iter().any(|e| matches!(
            e, ValidationError::InvalidFieldValue { field, .. } if field == "spec.preflight.timeout"
        )),
        "{:?}",
        validate_backup_config(&bad_to)
    );

    // Duplicate check name → rejected.
    let dup: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  checks:\n\
         \x20   - { name: same, expr: \"repository.ready\" }\n\
         \x20   - { name: same, expr: \"maintenance.hasRun\" }\n",
    );
    assert!(
        validate_backup_config(&dup).iter().any(|e| matches!(
            e, ValidationError::InvalidFieldValue { field, .. } if field.starts_with("spec.preflight.checks[")
        )),
        "{:?}",
        validate_backup_config(&dup)
    );

    // Bad expr (out-of-scope variable) → rejected.
    let bad_expr: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         preflight:\n  checks: [ { name: a, expr: \"bogus > 0\" } ]\n",
    );
    assert!(
        validate_backup_config(&bad_expr).iter().any(|e| matches!(
            e,
            ValidationError::Expr(ExprError::PreflightExprEval { .. })
        )),
        "{:?}",
        validate_backup_config(&bad_expr)
    );
}

#[test]
fn backup_config_validates_verification() {
    // New nested-quick shape is accepted.
    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\", jitter: 30m }\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );

    // GitHub #174: a re-applied OLD flat shape (`quick: { cron: ... }`) decodes with
    // schedule: None, and must be rejected with an actionable pointer to the move —
    // NOT a cryptic structural error. Assert the field AND the message text.
    let old_shape: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick: { cron: \"0 4 * * *\", jitter: 30m }\n",
    );
    let errs = validate_backup_config(&old_shape);
    let quick_err = errs
        .iter()
        .find_map(|e| match e {
            ValidationError::InvalidFieldValue { field, reason }
                if field == "spec.verification.quick.schedule" =>
            {
                Some(reason)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a quick.schedule rejection, got: {errs:?}"));
    assert!(
        quick_err.contains("verification.quick.schedule.cron")
            && quick_err.contains("move your cron/jitter/timezone fields under `schedule:`"),
        "message must name the move actionably, got: {quick_err:?}"
    );

    // A bad cron under the new schedule is still rejected (the schedule is validated).
    let bad_cron: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick:\n    schedule: { cron: \"not a cron\" }\n",
    );
    assert!(
        validate_backup_config(&bad_cron).iter().any(|e| matches!(
            e,
            ValidationError::Schedule(ScheduleError::InvalidCron { .. })
        )),
        "{:?}",
        validate_backup_config(&bad_cron)
    );

    // Quick entirely absent ⇒ no verification error (quick is opt-in).
    let no_quick: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  deep:\n    schedule: { cron: \"0 5 * * 0\" }\n",
    );
    assert!(
        validate_backup_config(&no_quick).is_empty(),
        "{:?}",
        validate_backup_config(&no_quick)
    );
}

#[test]
fn backup_config_validates_verification_tuning_knobs() {
    // Zero is rejected for the count knobs (>= 1) on both tiers.
    for (yaml, field) in [
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    parallel: 0\n",
            "SnapshotPolicy spec.verification.quick.parallel",
        ),
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    fileParallelism: 0\n",
            "SnapshotPolicy spec.verification.quick.fileParallelism",
        ),
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    fileQueueLength: 0\n",
            "SnapshotPolicy spec.verification.quick.fileQueueLength",
        ),
        (
            "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: data } } ]\n\
             verification:\n  deep:\n    schedule: { cron: \"0 5 * * 0\" }\n    parallel: 0\n",
            "SnapshotPolicy spec.verification.deep.parallel",
        ),
    ] {
        let spec: SnapshotPolicySpec = crate::testutil::from_yaml(yaml);
        let errs = validate_backup_config(&spec);
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field: f, .. } if f == field
            )),
            "expected a rejection of {field}, got: {errs:?}"
        );
    }

    // maxErrors: 0 is kopia's own default ("stop at first error") — unconstrained,
    // never rejected.
    let max_errors_zero: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  quick:\n    schedule: { cron: \"0 4 * * *\" }\n    maxErrors: 0\n",
    );
    assert!(
        validate_backup_config(&max_errors_zero).is_empty(),
        "{:?}",
        validate_backup_config(&max_errors_zero)
    );

    // Positive values on all knobs are accepted.
    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         verification:\n  \
           quick:\n    schedule: { cron: \"0 4 * * *\" }\n    parallel: 2\n    \
             fileParallelism: 4\n    fileQueueLength: 100\n    maxErrors: 1\n  \
           deep:\n    schedule: { cron: \"0 5 * * 0\" }\n    parallel: 2\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );
}

#[test]
fn backup_config_rejects_zero_upload_limit_mb() {
    // M4 flag sweep (issue #216 category sweep): `upload.limitMb` is a count
    // knob (require_min, same shared validator as the M2/M3 sweeps).
    let zero: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         upload:\n  limitMb: 0\n",
    );
    let errs = validate_backup_config(&zero);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field == "SnapshotPolicy spec.upload.limitMb"
        )),
        "expected a limitMb rejection, got: {errs:?}"
    );

    let ok: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         upload:\n  limitMb: 100\n",
    );
    assert!(
        validate_backup_config(&ok).is_empty(),
        "{:?}",
        validate_backup_config(&ok)
    );

    // Absent ⇒ no error (limitMb is opt-in).
    let absent: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n",
    );
    assert!(validate_backup_config(&absent).is_empty());
}
