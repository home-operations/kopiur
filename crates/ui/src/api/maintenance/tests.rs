use super::*;
use kopiur_api::testutil::from_yaml;

#[test]
fn an_operator_owned_maintenance_names_its_repository_owner() {
    let managed: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata:
  name: nas-maintenance
  namespace: media
  ownerReferences:
    - apiVersion: kopiur.home-operations.com/v1alpha1
      kind: Repository
      name: nas
      uid: 0000-1111
      controller: true
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/media/nas }
status:
  quick: { lastRunAt: "2026-09-08T09:00:00Z", nextScheduledAt: "2026-09-08T10:00:00Z" }
  full: { consecutiveFailures: 2, lastContentReclaimedBytes: 4096 }
"#,
    );
    let row = maintenance_row(&managed);
    assert!(row.managed_by_repository);
    assert_eq!(row.owner.as_deref(), Some("Repository/nas"));
    assert_eq!(row.repository, "Repository/media/nas");
    assert_eq!(
        row.quick.last_run_at.as_deref(),
        Some("2026-09-08T09:00:00Z")
    );
    assert_eq!(row.quick.consecutive_failures, 0);
    assert_eq!(row.full.consecutive_failures, 2);
    assert_eq!(row.full.last_content_reclaimed_bytes, Some(4096));
    assert_eq!(row.manual_run, None);
}

#[test]
fn a_maintenance_row_is_dated_by_when_it_went_wrong() {
    let failing: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: mine, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/repository/media/nas }
status:
  quick: { consecutiveFailures: 2 }
  conditions:
    - { type: Ready, status: "False", reason: Failed, message: broke, lastTransitionTime: "2026-09-08T04:00:00Z" }
"#,
    );
    assert_eq!(
        maintenance_row(&failing).failing_since.as_deref(),
        Some("2026-09-08T04:00:00+00:00")
    );
}

#[test]
fn a_hand_authored_maintenance_is_not_managed() {
    let foreign: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: mine, namespace: media }
spec:
  repository: { kind: ClusterRepository, name: shared }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/clusterrepository/shared }
"#,
    );
    let row = maintenance_row(&foreign);
    assert!(
        !row.managed_by_repository,
        "the operator honors this one but never rewrites it"
    );
    assert_eq!(row.owner, None);
    assert_eq!(
        row.repository, "ClusterRepository/shared",
        "a cluster repository reference is namespace-free"
    );
    assert_eq!(
        row.quick.consecutive_failures, 0,
        "a track that has never run still renders"
    );
}

#[test]
fn a_non_controller_owner_reference_does_not_make_it_managed() {
    // A plain (non-controller) ownerReference is a GC link, not the
    // operator's claim to author this object.
    let linked: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata:
  name: linked
  namespace: media
  ownerReferences:
    - apiVersion: kopiur.home-operations.com/v1alpha1
      kind: Repository
      name: nas
      uid: 0000-1111
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/media/nas }
"#,
    );
    assert!(!maintenance_row(&linked).managed_by_repository);
}

#[test]
fn a_manual_run_reports_its_mode_and_phase_verbatim() {
    let requested: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas-maintenance, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/media/nas }
status:
  manualRun:
    requestedAt: "2026-09-08T11:00:00Z"
    mode: full
    phase: Running
"#,
    );
    let run = maintenance_row(&requested)
        .manual_run
        .expect("a pending run shows");
    assert_eq!(run.requested_at.as_deref(), Some("2026-09-08T11:00:00Z"));
    assert_eq!(run.mode.as_deref(), Some("full"));
    assert_eq!(run.phase.as_deref(), Some("Running"));
    assert_eq!(run.completed_at, None);
}

#[test]
fn a_manual_run_phase_from_a_newer_operator_is_carried_through() {
    let odd: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas-maintenance, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/media/nas }
status:
  manualRun: { requestedAt: "2026-09-08T11:00:00Z", phase: Rechecking }
"#,
    );
    let run = maintenance_row(&odd).manual_run.unwrap();
    assert_eq!(
        run.phase.as_deref(),
        Some("Rechecking"),
        "an unrecognized phase is shown as written, never blanked"
    );
}
