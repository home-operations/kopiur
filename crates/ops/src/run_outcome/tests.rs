use super::*;

use kopiur_api::SnapshotPolicy;
use kopiur_api::testutil::from_yaml;

fn conditions(status: &str, message: &str) -> Vec<Condition> {
    let policy: SnapshotPolicy = from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: {{ name: nightly, namespace: media }}
spec:
  repository: {{ name: nas }}
  sources: [ {{ pvc: {{ name: data }} }} ]
status:
  conditions:
    - {{ type: LastRunSucceeded, status: "{status}", reason: R, message: "{message}", lastTransitionTime: "2026-06-11T12:00:00Z" }}
"#
    ));
    policy.status.unwrap().conditions
}

fn policy_with_trigger(
    spec_token: Option<&str>,
    status_token: &str,
    phase: &str,
) -> SnapshotPolicy {
    let spec_trigger = spec_token
        .map(|t| format!("trigger: {{ manual: {t} }}"))
        .unwrap_or_default();
    from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: {{ name: nightly, namespace: media }}
spec:
  repository: {{ name: nas }}
  sources: [ {{ pvc: {{ name: data }} }} ]
  {spec_trigger}
status:
  trigger: {{ manual: {status_token}, phase: {phase} }}
"#
    ))
}

#[test]
fn last_run_succeeded_reads_all_three_polarities() {
    assert_eq!(last_run_succeeded(&conditions("True", "ok")), Some(true));
    assert_eq!(
        last_run_succeeded(&conditions("False", "boom")),
        Some(false)
    );
    assert_eq!(last_run_succeeded(&conditions("Unknown", "")), None);
    assert_eq!(
        last_run_succeeded(&[]),
        None,
        "an absent condition is unknown"
    );
}

#[test]
fn the_failure_message_is_read_only_while_the_run_failed() {
    assert_eq!(
        last_run_failure(&conditions("False", "Snapshot media/nightly-1 failed")).as_deref(),
        Some("Snapshot media/nightly-1 failed")
    );
    assert_eq!(last_run_failure(&conditions("True", "ok")), None);
    assert_eq!(
        last_run_failure(&conditions("False", "")).as_deref(),
        Some("(no condition message; kubectl describe it)"),
        "an empty message still names that the run failed"
    );
}

#[test]
fn a_trigger_is_in_force_only_while_the_spec_still_carries_its_token() {
    let current = policy_with_trigger(Some("deploy-v2"), "deploy-v2", "Failed");
    assert_eq!(
        in_force_trigger(&current).and_then(|t| t.manual.as_deref()),
        Some("deploy-v2")
    );
    let removed = policy_with_trigger(None, "deploy-v2", "Failed");
    assert!(
        in_force_trigger(&removed).is_none(),
        "an unset token is history"
    );
    let changed = policy_with_trigger(Some("deploy-v3"), "deploy-v2", "Failed");
    assert!(
        in_force_trigger(&changed).is_none(),
        "a new token supersedes the recorded run before the controller observes it"
    );
}

#[test]
fn a_failed_last_run_is_dated_by_its_condition_transition() {
    assert_eq!(
        last_run_failed_at(&conditions("False", "x")).map(|t| t.to_rfc3339()),
        Some("2026-06-11T12:00:00+00:00".to_string())
    );
    assert_eq!(last_run_failed_at(&conditions("True", "ok")), None);
    assert_eq!(last_run_failed_at(&conditions("Unknown", "none")), None);
    assert_eq!(last_run_failed_at(&[]), None);
}
