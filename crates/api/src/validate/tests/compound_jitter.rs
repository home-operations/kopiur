//! #892: a jitter may be a compound Go duration (`2h30m`), which is what the
//! docs suggest for spreading a repository's verifications. It must pass
//! admission wherever a jitter is accepted, and the 24h cap must still apply
//! to a value written that way.

use super::*;

fn policy_with_verify_jitter(quick: &str, deep: &str) -> SnapshotPolicySpec {
    yaml(&format!(
        "repository: {{ kind: Repository, name: nas }}\n\
         sources: [{{ pvc: {{ name: data }} }}]\n\
         verification:\n\
         \x20 quick: {{ schedule: {{ cron: \"0 4 * * *\", jitter: {quick} }} }}\n\
         \x20 deep: {{ schedule: {{ cron: \"0 5 * * 0\", jitter: {deep} }} }}\n"
    ))
}

#[test]
fn a_compound_jitter_is_admitted_on_a_snapshot_schedule() {
    for jitter in ["2h30m", "1h30m15s", "90m30s"] {
        let spec = schedule_yaml(&format!("  jitter: {jitter}\n"));
        assert_eq!(
            validate_backup_schedule(&spec),
            vec![],
            "{jitter}: the shared validator"
        );
        assert_eq!(
            validate_backup_schedule_admission_extras(&spec),
            vec![],
            "{jitter}: the admission-only bound"
        );
    }
}

#[test]
fn a_compound_jitter_is_admitted_on_both_verification_tiers() {
    let spec = policy_with_verify_jitter("2h30m", "1h30m15s");
    assert_eq!(
        validate_backup_config(&spec),
        vec![],
        "the shared validator"
    );
    assert_eq!(
        validate_backup_config_admission_extras(&spec),
        vec![],
        "the admission-only bound"
    );
}

/// The 24h cap is on the DURATION, however it is spelled: a compound value
/// one second over is denied on both tiers, with the same what/why/fix.
#[test]
fn an_over_cap_compound_verification_jitter_is_still_denied() {
    for over in ["24h1s", "23h60m1s", "12h720m30s"] {
        let errs = validate_backup_config_admission_extras(&policy_with_verify_jitter(over, over));
        let fields: Vec<&str> = errs
            .iter()
            .map(|e| match e {
                ValidationError::InvalidFieldValue { field, reason } => {
                    assert!(
                        reason.contains("exceeds the 24h maximum"),
                        "{over}: {reason}"
                    );
                    field.as_str()
                }
                other => panic!("{over}: expected InvalidFieldValue, got {other:?}"),
            })
            .collect();
        assert_eq!(
            fields,
            [
                "spec.verification.quick.schedule.jitter",
                "spec.verification.deep.schedule.jitter"
            ],
            "{over}"
        );
    }
    // Exactly 24h, written compound, is inside the (inclusive) cap.
    assert_eq!(
        validate_backup_config_admission_extras(&policy_with_verify_jitter("23h60m", "23h59m60s")),
        vec![]
    );
}

/// A compound value that does not parse is refused as a duration, not let
/// through as "no jitter".
#[test]
fn a_malformed_compound_jitter_is_refused() {
    for bad in ["1h30", "2h30x", "h30m", "1.5h30m"] {
        let spec = schedule_yaml(&format!("  jitter: {bad}\n"));
        assert!(
            !validate_backup_schedule(&spec).is_empty(),
            "{bad} must be refused"
        );
    }
}
