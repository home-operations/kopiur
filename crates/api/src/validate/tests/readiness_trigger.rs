use super::*;

fn policy(extra: &str) -> SnapshotPolicySpec {
    crate::testutil::from_yaml(&format!(
        "repository: {{ kind: Repository, name: r }}\n\
         sources: [ {{ pvc: {{ name: data }} }} ]\n{extra}"
    ))
}

/// The single error on `field`, or a panic naming everything that came back.
fn only_err<'a>(errs: &'a [ValidationError], field: &str) -> &'a ValidationError {
    let hits: Vec<&ValidationError> = errs
        .iter()
        .filter(|e| matches!(e, ValidationError::InvalidFieldValue { field: f, .. } if f == field))
        .collect();
    assert_eq!(hits.len(), 1, "expected one error on {field}, got {errs:?}");
    hits[0]
}

/// The reason of the single error on `field` ([`only_err`]).
fn only_error_on<'a>(errs: &'a [ValidationError], field: &str) -> &'a str {
    match only_err(errs, field) {
        ValidationError::InvalidFieldValue { reason, .. } => reason.as_str(),
        other => panic!("not an InvalidFieldValue: {other:?}"),
    }
}

#[test]
fn trigger_token_empty_rejected() {
    let errs = validate_backup_config(&policy("trigger: { manual: \"\" }\n"));
    let reason = only_error_on(&errs, "spec.trigger.manual");
    assert!(reason.contains("empty"), "{reason}");
    assert!(reason.contains("Fix:"), "{reason}");
    let err = only_err(&errs, "spec.trigger.manual");
    assert_eq!(crate::message_shape_issue(&err.to_string()), None, "{err}");
}

#[test]
fn trigger_token_whitespace_only_rejected() {
    for token in [" ", "   ", "\\t", " \\n "] {
        let errs =
            validate_backup_config(&policy(&format!("trigger: {{ manual: \"{token}\" }}\n")));
        let reason = only_error_on(&errs, "spec.trigger.manual");
        assert!(reason.contains("empty"), "{token:?}: {reason}");
        assert!(reason.contains("Fix:"), "{reason}");
    }
}

#[test]
fn trigger_token_254_bytes_rejected() {
    let token = "a".repeat(254);
    let errs = validate_backup_config(&policy(&format!("trigger: {{ manual: \"{token}\" }}\n")));
    let reason = only_error_on(&errs, "spec.trigger.manual");
    assert!(reason.contains("254"), "{reason}");
    assert!(reason.contains("253"), "{reason}");
    let err = only_err(&errs, "spec.trigger.manual");
    assert_eq!(crate::message_shape_issue(&err.to_string()), None, "{err}");
}

#[test]
fn trigger_token_253_bytes_ok() {
    let token = "a".repeat(crate::consts::MAX_TRIGGER_TOKEN_BYTES);
    let spec = policy(&format!("trigger: {{ manual: \"{token}\" }}\n"));
    assert!(
        validate_backup_config(&spec).is_empty(),
        "{:?}",
        validate_backup_config(&spec)
    );
    // The cap is BYTES, not characters: 127 two-byte chars = 254 bytes.
    let multibyte = "é".repeat(127);
    let errs = validate_backup_config(&policy(&format!(
        "trigger: {{ manual: \"{multibyte}\" }}\n"
    )));
    only_error_on(&errs, "spec.trigger.manual");
    // An absent token (trigger block with only knobs) is valid.
    assert!(validate_backup_config(&policy("trigger: { onNoSources: Hold }\n")).is_empty());
}

#[test]
fn failure_threshold_zero_rejected() {
    // Policy.
    let errs = validate_backup_config(&policy("readiness: { failureThreshold: 0 }\n"));
    let reason = only_error_on(&errs, "spec.readiness.failureThreshold");
    assert!(reason.contains("at least 1 (got 0)"), "{reason}");
    assert!(validate_backup_config(&policy("readiness: { failureThreshold: 1 }\n")).is_empty());

    // Schedule.
    let sched = |t: u32| -> SnapshotScheduleSpec {
        crate::testutil::from_yaml(&format!(
            "policyRef: {{ name: p }}\nschedule: {{ cron: \"0 2 * * *\" }}\n\
             readiness: {{ mode: RunOutcome, failureThreshold: {t} }}\n"
        ))
    };
    only_error_on(
        &validate_backup_schedule(&sched(0)),
        "spec.readiness.failureThreshold",
    );
    assert!(validate_backup_schedule(&sched(2)).is_empty());

    // Maintenance.
    let maint = |t: u32| -> crate::maintenance::MaintenanceSpec {
        crate::testutil::from_yaml(&format!(
            "repository: {{ kind: Repository, name: nas }}\n\
             ownership: {{ owner: kopiur/nas }}\n\
             schedule:\n\
             \x20 quick: {{ cron: \"0 */6 * * *\" }}\n\
             \x20 full: {{ cron: \"0 3 * * 0\" }}\n\
             readiness: {{ failureThreshold: {t} }}\n"
        ))
    };
    only_error_on(
        &validate_maintenance(&maint(0)),
        "spec.readiness.failureThreshold",
    );
    assert!(validate_maintenance(&maint(1)).is_empty());
}
