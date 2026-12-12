use super::*;
use crate::error::ScheduleError;

// --- validate_cron ---

#[test]
fn valid_cron_expressions_pass() {
    for expr in ["0 2 * * *", "*/15 * * * *", "0 0 1 1 *", "0 */6 * * *"] {
        assert!(validate_cron(expr).is_ok(), "{expr} should be valid");
    }
}

#[test]
fn jenkins_h_cron_passes_via_placeholder() {
    // H is substituted to 0 for shape-validation; real spread is in jitter.
    assert!(validate_cron("H 2 * * *").is_ok());
    assert!(validate_cron("H H * * *").is_ok());
}

#[test]
fn malformed_cron_is_rejected() {
    for expr in ["not a cron", "99 99 99 99 99", ""] {
        assert!(
            matches!(
                validate_cron(expr),
                Err(ValidationError::Schedule(ScheduleError::InvalidCron { .. }))
            ),
            "{expr} should be rejected"
        );
    }
}

#[test]
fn six_and_seven_field_crons_stay_rejected() {
    // The accepted grammar is standard 5-field cron ONLY. croner 3's default
    // parser accepts optional seconds (6 fields) and year (7 fields); kopiur
    // pins both off (jitter::cron_parser) — widening the grammar would bypass
    // substitute_h's positional field math and change scheduling semantics.
    for expr in ["*/30 * * * * *", "0 0 2 * * 1", "0 0 2 * * 1 2030"] {
        assert!(
            matches!(
                validate_cron(expr),
                Err(ValidationError::Schedule(ScheduleError::InvalidCron { .. }))
            ),
            "{expr} (6/7-field) should be rejected"
        );
    }
}

#[test]
fn backup_schedule_aggregate_rejects_bad_cron() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    let spec = SnapshotScheduleSpec {
        policy_ref: Some(PolicyRef {
            name: "c".into(),
            namespace: None,
        }),
        policy_selector: None,
        schedule: ScheduleSpec {
            cron: "totally bad".into(),
            jitter: None,
            timezone: None,
            run_on_create: false,
            suspend: false,
            concurrency_policy: Default::default(),
            starting_deadline_seconds: None,
        },
        failed_jobs_history_limit: None,
        deletion: None,
        readiness: None,
    };
    let errs = validate_backup_schedule(&spec);
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::Schedule(ScheduleError::InvalidCron { .. })
    )));
}

#[test]
fn backup_schedule_aggregate_rejects_bad_timezone() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    let spec = SnapshotScheduleSpec {
        policy_ref: Some(PolicyRef {
            name: "c".into(),
            namespace: None,
        }),
        policy_selector: None,
        schedule: ScheduleSpec {
            cron: "0 2 * * *".into(),
            jitter: None,
            timezone: Some("America/Chicgo".into()), // typo'd IANA name
            run_on_create: false,
            suspend: false,
            concurrency_policy: Default::default(),
            starting_deadline_seconds: None,
        },
        failed_jobs_history_limit: None,
        deletion: None,
        readiness: None,
    };
    let errs = validate_backup_schedule(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Schedule(ScheduleError::InvalidTimezone { .. })
        )),
        "a typo'd timezone must be rejected at admission: {errs:?}"
    );
}

#[test]
fn backup_schedule_aggregate_rejects_bad_jitter() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    let mk = |jitter: &str| SnapshotScheduleSpec {
        policy_ref: Some(PolicyRef {
            name: "c".into(),
            namespace: None,
        }),
        policy_selector: None,
        schedule: ScheduleSpec {
            cron: "0 2 * * *".into(),
            jitter: Some(jitter.into()),
            timezone: None,
            run_on_create: false,
            suspend: false,
            concurrency_policy: Default::default(),
            starting_deadline_seconds: None,
        },
        failed_jobs_history_limit: None,
        deletion: None,
        readiness: None,
    };
    // Unparseable / overflowing jitter is rejected at admission rather than silently
    // degrading to no-jitter at reconcile.
    for bad in ["every-hour", "9999999999999999h"] {
        let errs = validate_backup_schedule(&mk(bad));
        assert!(
            errs.iter().any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field, .. } if field == "spec.schedule.jitter"
            )),
            "jitter {bad:?} must be rejected: {errs:?}"
        );
    }
    // A valid jitter is accepted.
    assert!(validate_backup_schedule(&mk("30m")).is_empty());
}

// --- §10 policyRef XOR policySelector ---

#[test]
fn schedule_requires_exactly_one_policy_target() {
    use crate::common::PolicyRef;
    use crate::snapshot_schedule::ScheduleSpec;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
    let base_schedule = || ScheduleSpec {
        cron: "0 2 * * *".into(),
        jitter: None,
        timezone: None,
        run_on_create: false,
        suspend: false,
        concurrency_policy: Default::default(),
        starting_deadline_seconds: None,
    };
    let pref = || {
        Some(PolicyRef {
            name: "pg".into(),
            namespace: None,
        })
    };
    let sel = || Some(LabelSelector::default());

    // Neither → MissingRequiredField.
    let neither = SnapshotScheduleSpec {
        policy_ref: None,
        policy_selector: None,
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
        readiness: None,
    };
    assert!(matches!(
        validate_schedule_policy_target(&neither),
        Err(ValidationError::MissingRequiredField { .. })
    ));

    // Both → MutuallyExclusive.
    let both = SnapshotScheduleSpec {
        policy_ref: pref(),
        policy_selector: sel(),
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
        readiness: None,
    };
    assert!(matches!(
        validate_schedule_policy_target(&both),
        Err(ValidationError::MutuallyExclusive { .. })
    ));

    // Exactly one (either form) → ok.
    let only_ref = SnapshotScheduleSpec {
        policy_ref: pref(),
        policy_selector: None,
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
        readiness: None,
    };
    let only_sel = SnapshotScheduleSpec {
        policy_ref: None,
        policy_selector: sel(),
        schedule: base_schedule(),
        failed_jobs_history_limit: None,
        deletion: None,
        readiness: None,
    };
    assert!(validate_schedule_policy_target(&only_ref).is_ok());
    assert!(validate_schedule_policy_target(&only_sel).is_ok());
    // The aggregate validator surfaces the XOR problem too.
    assert!(
        validate_backup_schedule(&neither)
            .iter()
            .any(|e| matches!(e, ValidationError::MissingRequiredField { .. }))
    );
}

// --- schedule_cr_growth_warning (issue #249) ---

#[test]
fn hourly_or_slower_schedules_get_no_growth_warning() {
    // Hourly, jittered-hourly (H is minute-of-window, not cadence), and daily are
    // all within the "one CR per hour or less" comfort zone → no warning.
    for cron in ["0 * * * *", "H * * * *", "0 2 * * *", "0 0 * * 0"] {
        assert_eq!(
            schedule_cr_growth_warning(cron),
            None,
            "{cron} should not warn"
        );
    }
}

#[test]
fn sub_hourly_schedules_warn_with_the_fires_per_hour_count() {
    let ten = schedule_cr_growth_warning("*/10 * * * *").expect("*/10 warns");
    assert!(ten.contains("6×/hour"), "{ten}");
    assert!(
        ten.contains("https://kopiur.home-operations.com/backups/"),
        "{ten}"
    );
    let five = schedule_cr_growth_warning("*/5 * * * *").expect("*/5 warns");
    assert!(five.contains("12×/hour"), "{five}");
    let twice = schedule_cr_growth_warning("0,30 * * * *").expect("0,30 warns");
    assert!(twice.contains("2×/hour"), "{twice}");
}

#[test]
fn day_constrained_sub_hourly_schedule_still_warns() {
    // The window anchors on the cron's FIRST fire, so a Sunday-only every-10-min
    // schedule is measured during an active hour (a fixed Monday hour would miss it).
    let w = schedule_cr_growth_warning("*/10 * * * 0").expect("sunday */10 warns");
    assert!(w.contains("6×/hour"), "{w}");
}

// --- #547: Job-name length warnings (WorkloadWithJob `<job>-pgt-0`) -----------

#[test]
fn job_name_length_warning_only_past_the_job_name_budget() {
    use crate::consts::JOB_NAME_MAX;
    assert_eq!(job_name_length_warning("Snapshot", "db-1"), None);
    assert_eq!(
        job_name_length_warning("Restore", &"r".repeat(JOB_NAME_MAX)),
        None
    );
    let long = "r".repeat(JOB_NAME_MAX + 1);
    let w = job_name_length_warning("Restore", &long).expect("58 chars warns");
    assert!(w.contains(&long), "{w}");
    assert!(w.contains("58 characters"), "{w}");
    assert!(w.contains("Fix:"), "{w}");
    assert!(w.contains("57"), "{w}");
}

#[test]
fn scheduled_job_name_length_warning_accounts_for_the_slot_stamp() {
    // `<schedule>-<14 digits>` is 15 longer than the schedule name.
    assert_eq!(scheduled_job_name_length_warning(&"s".repeat(42)), None);
    let w = scheduled_job_name_length_warning(&"s".repeat(43)).expect("43 + 15 = 58 warns");
    assert!(w.contains("58-character"), "{w}");
    assert!(w.contains("Fix:"), "{w}");
}
