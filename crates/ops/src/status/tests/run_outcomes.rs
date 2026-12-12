//! Run outcomes in the status report: the schedule streak, `LastRunSucceeded`
//! on every run-spawning parent, the policy's manual trigger, and the
//! maintenance tracks' latest verdicts.

use super::*;

use kopiur_api::Maintenance;

fn failing_schedule() -> SnapshotSchedule {
    from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly, namespace: media }
spec:
  policyRef: { name: nightly }
  schedule: { cron: "0 2 * * *" }
status:
  consecutiveFailures: 3
  conditions:
    - { type: LastRunSucceeded, status: "False", reason: RunFailed, message: "1 of 1 Snapshot failed: nightly-20260611020000", lastTransitionTime: "2026-06-11T02:05:00Z" }
"#,
    )
}

fn triggered_policy() -> SnapshotPolicy {
    from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { name: nas }
  sources: [ { pvc: { name: data } } ]
  readiness: { mode: RunOutcome }
  trigger: { manual: deploy-v2 }
status:
  trigger: { manual: deploy-v2, phase: Failed, snapshots: [nightly-trigger-1a2b3c4d] }
  conditions:
    - { type: LastRunSucceeded, status: "True", reason: RunSucceeded, message: ok, lastTransitionTime: "2026-06-11T02:05:00Z" }
"#,
    )
}

fn maintenance(repo: &str, full_outcome: &str, last_run: &str) -> Maintenance {
    from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: {{ name: {repo}, namespace: media }}
spec:
  repository: {{ kind: Repository, name: {repo} }}
  schedule: {{ quick: {{ cron: "0 * * * *" }}, full: {{ cron: "0 4 * * 0" }} }}
  ownership: {{ owner: kopiur/repository/media/{repo} }}
status:
  quick: {{ lastOutcome: Succeeded }}
  full: {{ lastOutcome: {full_outcome}, consecutiveFailures: 2 }}
  conditions:
    - {{ type: LastRunSucceeded, status: "{last_run}", reason: R, message: "full maintenance failed", lastTransitionTime: "2026-06-11T04:05:00Z" }}
"#
    ))
}

#[test]
fn status_report_schedule_streak_from_status() {
    let inputs = StatusInputs {
        schedules: vec![failing_schedule()],
        ..StatusInputs::default()
    };
    let report = build_report(&inputs, None);
    let row = &report.schedules[0];
    assert_eq!(row.consecutive_failures, Some(3));
    assert_eq!(row.last_run_succeeded, Some(false));
    assert_eq!(
        row.last_run_problem.as_deref(),
        Some("1 of 1 Snapshot failed: nightly-20260611020000")
    );
}

#[test]
fn a_schedule_that_never_completed_a_run_reports_no_verdict() {
    let schedule: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly, namespace: media }
spec:
  policyRef: { name: nightly }
  schedule: { cron: "0 2 * * *" }
"#,
    );
    let inputs = StatusInputs {
        schedules: vec![schedule],
        ..StatusInputs::default()
    };
    let row = &build_report(&inputs, None).schedules[0];
    assert_eq!(row.last_run_succeeded, None);
    assert_eq!(row.last_run_problem, None);
}

#[test]
fn a_policy_row_carries_its_verdict_and_trigger_phase() {
    let inputs = StatusInputs {
        policies: vec![triggered_policy()],
        ..StatusInputs::default()
    };
    let row = &build_report(&inputs, None).policies[0];
    assert_eq!(row.last_run_succeeded, Some(true));
    assert_eq!(row.last_run_problem, None);
    assert_eq!(row.trigger_phase.as_deref(), Some("Failed"));
    assert_eq!(row.trigger_token.as_deref(), Some("deploy-v2"));
    assert_eq!(
        row.trigger_in_force,
        Some(true),
        "the spec still carries the token"
    );
}

#[test]
fn maintenance_rows_carry_each_tracks_latest_outcome() {
    let inputs = StatusInputs {
        maintenances: Some(vec![maintenance("nas", "Failed", "False")]),
        ..StatusInputs::default()
    };
    let report = build_report(&inputs, None);
    let row = &report.maintenances[0];
    assert_eq!(row.repository, "Repository/media/nas");
    assert_eq!(row.quick_last_outcome.as_deref(), Some("Succeeded"));
    assert_eq!(row.full_last_outcome.as_deref(), Some("Failed"));
    assert_eq!(row.full_consecutive_failures, Some(2));
    assert_eq!(row.last_run_succeeded, Some(false));
    assert_eq!(
        row.last_run_problem.as_deref(),
        Some("full maintenance failed")
    );
}

#[test]
fn the_repository_filter_reaches_maintenance() {
    let inputs = StatusInputs {
        maintenances: Some(vec![
            maintenance("nas", "Succeeded", "True"),
            maintenance("offsite", "Succeeded", "True"),
        ]),
        ..StatusInputs::default()
    };
    let filter = RepoFilter {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("media".into()),
        uid: "uid-nas".into(),
    };
    let report = build_report(&inputs, Some(&filter));
    let names: Vec<&str> = report
        .maintenances
        .iter()
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(names, ["nas"]);
}
