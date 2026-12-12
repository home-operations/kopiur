//! #871 D18: the STALLED section lists every run-spawning kind that can stall
//! on a run outcome — schedules and maintenances too, not only policies — and
//! a trigger the spec no longer carries is history (`trigger_in_force: false`).

use super::*;

use kopiur_api::Maintenance;

const STALLED: &str = r#"
    - { type: Stalled, status: "True", reason: LastRunFailed, message: "the last 1 run(s) failed", lastTransitionTime: "2026-06-11T02:05:00Z" }"#;

#[test]
fn a_stalled_schedule_and_maintenance_appear_in_the_stalled_section() {
    let schedule: SnapshotSchedule = from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: {{ name: nightly, namespace: media }}
spec:
  policyRef: {{ name: nightly }}
  schedule: {{ cron: "0 2 * * *" }}
status:
  conditions:{STALLED}
"#
    ));
    let maintenance: Maintenance = from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: {{ name: nas, namespace: media }}
spec:
  repository: {{ kind: Repository, name: nas }}
  schedule: {{ quick: {{ cron: "0 * * * *" }}, full: {{ cron: "0 4 * * 0" }} }}
  ownership: {{ owner: kopiur/repository/media/nas }}
status:
  conditions:{STALLED}
"#
    ));
    let inputs = StatusInputs {
        schedules: vec![schedule],
        maintenances: Some(vec![maintenance]),
        ..StatusInputs::default()
    };
    let report = build_report(&inputs, None);
    let kinds: Vec<&str> = report.stalled.iter().map(|s| s.kind.as_str()).collect();
    assert!(kinds.contains(&"SnapshotSchedule"), "{kinds:?}");
    assert!(kinds.contains(&"Maintenance"), "{kinds:?}");
    for row in &report.stalled {
        assert_eq!(
            row.object,
            format!(
                "media/{}",
                if row.kind == "Maintenance" {
                    "nas"
                } else {
                    "nightly"
                }
            )
        );
        assert!(row.message.contains("failed"), "{row:?}");
    }
}

#[test]
fn a_removed_trigger_is_not_in_force() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { name: nas }
  sources: [ { pvc: { name: data } } ]
status:
  trigger: { manual: deploy-v1, phase: Failed }
"#,
    );
    let inputs = StatusInputs {
        policies: vec![policy],
        ..StatusInputs::default()
    };
    let row = &build_report(&inputs, None).policies[0];
    assert_eq!(row.trigger_in_force, Some(false));
}
