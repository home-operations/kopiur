//! The run-outcome fields on the policy, schedule and maintenance rows.

use kopiur_api::testutil::from_yaml;
use kopiur_api::{Maintenance, SnapshotPolicy, SnapshotSchedule};
use kopiur_ui_model::views::{ReadinessModeView, RunVerdictView, TriggerPhaseView, TriggerView};

use crate::api::maintenance::maintenance_row;
use crate::api::policies::view_row_of;
use crate::api::repository_refs::tests::everywhere;
use crate::api::schedules::schedule_row;

fn policy(spec_extra: &str, status: &str) -> SnapshotPolicy {
    from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: {{ name: nightly, namespace: media }}
spec:
  repository: {{ name: nas }}
  sources: [ {{ pvc: {{ name: data }} }} ]
{spec_extra}
{status}
"#
    ))
}

#[test]
fn a_policy_row_carries_readiness_verdict_and_trigger() {
    let p = policy(
        "  readiness: { mode: RunOutcome }\n  trigger: { manual: deploy-v2 }",
        r#"status:
  trigger:
    manual: deploy-v2
    phase: Failed
    reason: "1 of 1 Snapshot failed"
    snapshots: [nightly-trigger-1a2b3c4d]
    requestedAt: "2026-06-11T02:00:00Z"
    completedAt: "2026-06-11T02:05:00Z"
  conditions:
    - { type: LastRunSucceeded, status: "False", reason: RunFailed, message: "cell #data failed: nightly-trigger-1a2b3c4d", lastTransitionTime: "2026-06-11T02:05:00Z" }"#,
    );
    let row = view_row_of(&p, &everywhere(&["Repository/media/nas"]));
    assert_eq!(row.readiness_mode, ReadinessModeView::RunOutcome);
    assert_eq!(row.last_run_succeeded, Some(false));
    assert_eq!(
        row.last_run_failure.as_deref(),
        Some("cell #data failed: nightly-trigger-1a2b3c4d")
    );
    assert_eq!(
        row.trigger,
        Some(TriggerView {
            requested: Some("deploy-v2".into()),
            observed: Some("deploy-v2".into()),
            in_force: true,
            phase: Some(TriggerPhaseView::Failed),
            reason: Some("1 of 1 Snapshot failed".into()),
            snapshots: vec!["nightly-trigger-1a2b3c4d".into()],
            requested_at: Some("2026-06-11T02:00:00Z".into()),
            completed_at: Some("2026-06-11T02:05:00Z".into()),
        })
    );
}

#[test]
fn a_policy_without_readiness_or_trigger_reads_the_defaults() {
    let row = view_row_of(&policy("", ""), &everywhere(&["Repository/media/nas"]));
    assert_eq!(row.readiness_mode, ReadinessModeView::Reconciled);
    assert_eq!(row.last_run_succeeded, None);
    assert_eq!(row.last_run_failure, None);
    assert_eq!(row.trigger, None);
}

#[test]
fn a_new_token_the_controller_has_not_observed_is_not_in_force() {
    let p = policy(
        "  trigger: { manual: deploy-v3 }",
        "status:\n  trigger: { manual: deploy-v2, phase: Succeeded }",
    );
    let trigger = view_row_of(&p, &everywhere(&["Repository/media/nas"]))
        .trigger
        .expect("a trigger view");
    assert_eq!(trigger.requested.as_deref(), Some("deploy-v3"));
    assert_eq!(trigger.observed.as_deref(), Some("deploy-v2"));
    assert!(!trigger.in_force);
    // Requested but never recorded: the view still shows the ask.
    let fresh = view_row_of(
        &policy("  trigger: { manual: deploy-v1 }", ""),
        &everywhere(&["Repository/media/nas"]),
    );
    let trigger = fresh.trigger.expect("a requested-only trigger view");
    assert_eq!(trigger.observed, None);
    assert_eq!(trigger.phase, None);
    assert!(!trigger.in_force);
}

#[test]
fn an_unknown_trigger_phase_keeps_the_operators_string() {
    let p = policy(
        "  trigger: { manual: t }",
        "status:\n  trigger: { manual: t, phase: Exploded }",
    );
    assert_eq!(
        view_row_of(&p, &everywhere(&["Repository/media/nas"]))
            .trigger
            .and_then(|t| t.phase),
        Some(TriggerPhaseView::Unknown {
            raw: "Exploded".into()
        })
    );
}

#[test]
fn a_schedule_row_carries_readiness_and_verdict() {
    let s: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly, namespace: media }
spec:
  policyRef: { name: nightly }
  schedule: { cron: "0 2 * * *" }
  readiness: { mode: RunOutcome, failureThreshold: 3 }
status:
  consecutiveFailures: 2
  conditions:
    - { type: LastRunSucceeded, status: "False", reason: RunFailed, message: "1 of 1 Snapshot failed: nightly-20260611020000", lastTransitionTime: "2026-06-11T02:05:00Z" }
"#,
    );
    let row = schedule_row(&s);
    assert_eq!(row.readiness_mode, ReadinessModeView::RunOutcome);
    assert_eq!(row.consecutive_failures, 2);
    assert_eq!(row.last_run_succeeded, Some(false));
    assert_eq!(
        row.last_run_failure.as_deref(),
        Some("1 of 1 Snapshot failed: nightly-20260611020000")
    );
}

#[test]
fn a_maintenance_row_carries_each_tracks_outcome() {
    let m: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/repository/media/nas }
status:
  quick: { lastOutcome: Succeeded }
  full: { lastOutcome: Failed, consecutiveFailures: 1 }
  conditions:
    - { type: LastRunSucceeded, status: "True", reason: RunSucceeded, message: ok, lastTransitionTime: "2026-06-11T04:05:00Z" }
"#,
    );
    let row = maintenance_row(&m);
    assert_eq!(row.readiness_mode, ReadinessModeView::Reconciled);
    assert_eq!(row.quick.last_outcome, Some(RunVerdictView::Succeeded));
    assert_eq!(row.full.last_outcome, Some(RunVerdictView::Failed));
    assert_eq!(row.last_run_succeeded, Some(true));
    assert_eq!(
        row.last_run_failure, None,
        "no failure message while it succeeded"
    );
}
