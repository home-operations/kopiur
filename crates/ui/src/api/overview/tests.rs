use super::*;
use crate::api::repository_refs::tests::everywhere;
use kopiur_api::testutil::from_yaml;

fn snap(name: &str, phase: &str, start: &str) -> Arc<Snapshot> {
    Arc::new(from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: {{ name: {name}, namespace: media, creationTimestamp: "{start}" }}
spec: {{ policyRef: {{ name: nightly }} }}
status: {{ phase: {phase}, timing: {{ startTime: "{start}" }} }}
"#
    )))
}

#[test]
fn snapshot_phases_bucket_into_health_and_an_unrecognised_one_is_unknown() {
    let at = "2026-10-08T10:00:00Z";
    assert_eq!(
        snapshot_health(&snap("a", "Succeeded", at)),
        Health::Healthy
    );
    assert_eq!(
        snapshot_health(&snap("b", "Unchanged", at)),
        Health::Healthy
    );
    assert_eq!(snapshot_health(&snap("c", "Running", at)), Health::Pending);
    assert_eq!(snapshot_health(&snap("d", "Failed", at)), Health::Failed);
    assert_eq!(
        snapshot_health(&snap("e", "Discovered", at)),
        Health::Healthy,
        "a found backup is a known, normal state"
    );
    assert_eq!(
        snapshot_health(&snap("f", "Archiving", at)),
        Health::Unknown,
        "a phase from a newer operator is never counted as healthy"
    );
}

#[test]
fn restore_and_replication_phases_bucket_into_health() {
    let restore = |phase: &str| -> Restore {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: {{ name: r, namespace: media }}
spec: {{ source: {{ snapshotRef: {{ name: s }} }}, target: {{ pvcRef: {{ name: data }} }} }}
status: {{ phase: {phase} }}
"#
        ))
    };
    assert_eq!(restore_health(&restore("Completed")), Health::Healthy);
    assert_eq!(restore_health(&restore("Restoring")), Health::Pending);
    assert_eq!(restore_health(&restore("Failed")), Health::Failed);
    assert_eq!(restore_health(&restore("Teleporting")), Health::Unknown);
}

/// #689 on the overview: `spec.suspend` is the only thing that says suspended,
/// as the graph and the lists show it.
#[test]
fn a_replication_is_suspended_by_its_spec_not_by_its_phase() {
    let repository = |suspend: bool, phase: &str| -> RepositoryReplication {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: RepositoryReplication
metadata: {{ name: r, namespace: media }}
spec:
  sourceRef: {{ kind: Repository, name: nas }}
  destination: {{ s3: {{ bucket: dr }} }}
  schedule: {{ cron: "0 5 * * *" }}
  suspend: {suspend}
status: {{ phase: {phase} }}
"#
        ))
    };
    let snapshot = |suspend: bool, phase: &str| -> SnapshotReplication {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: {{ name: r, namespace: media }}
spec:
  sourceRef: {{ kind: Repository, name: nas }}
  destinationRef: {{ kind: Repository, name: dst }}
  schedule: {{ cron: "0 5 * * *" }}
  suspend: {suspend}
status: {{ phase: {phase} }}
"#
        ))
    };
    for (suspend, phase, want) in [
        (true, "Failed", Health::Suspended),
        (true, "Succeeded", Health::Suspended),
        (false, "Suspended", Health::Pending),
        (false, "Succeeded", Health::Healthy),
        (false, "Failed", Health::Failed),
        (false, "Mirroring", Health::Unknown),
    ] {
        assert_eq!(
            repository_replication_health(&repository(suspend, phase)),
            want,
            "{suspend} {phase}"
        );
        assert_eq!(
            snapshot_replication_health(&snapshot(suspend, phase)),
            want,
            "{suspend} {phase}"
        );
    }
}

/// A gate that stops a schedule firing means no backups run, while suspend and
/// the failure count both look fine.
#[test]
fn a_gated_schedule_is_failed_and_its_row_names_the_gate() {
    use kopiur_api::consts;
    let gated = |suspend: bool, condition: &str, status: &str, reason: &str| -> SnapshotSchedule {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: {{ name: cron, namespace: media }}
spec: {{ policyRef: {{ name: nightly }}, schedule: {{ cron: "0 2 * * *", suspend: {suspend} }} }}
status:
  consecutiveFailures: 0
  conditions:
    - {{ type: {condition}, status: "{status}", reason: {reason}, message: m, lastTransitionTime: "2026-10-08T10:00:00Z" }}
"#
        ))
    };
    for (condition, blocked, clear, reason) in [
        (
            consts::SCHEDULE_RUNNABLE_CONDITION,
            "False",
            "True",
            consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
        ),
        (
            consts::SCHEDULE_FANOUT_CAPPED_CONDITION,
            "True",
            "False",
            consts::FANOUT_TOO_LARGE_REASON,
        ),
    ] {
        let blocked = gated(false, condition, blocked, reason);
        assert_eq!(schedule_health(&blocked), Health::Failed, "{condition}");
        let row = crate::api::schedules::schedule_row(&blocked);
        assert_eq!(row.gates.len(), 1);
        assert_eq!(row.gates[0].condition, condition);
        assert_eq!(row.gates[0].reason, reason);

        let clear = gated(false, condition, clear, "Fine");
        assert_eq!(schedule_health(&clear), Health::Healthy, "{condition}");
        assert!(crate::api::schedules::schedule_row(&clear).gates.is_empty());
    }
    let suspended = gated(
        true,
        consts::SCHEDULE_RUNNABLE_CONDITION,
        "False",
        consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
    );
    assert_eq!(schedule_health(&suspended), Health::Suspended);
}

/// A restore that failed weeks ago is history; one that is not finished is
/// current however old it is.
#[test]
fn finished_restores_leave_the_overview_after_the_window() {
    let restore = |name: &str, phase: &str, status: &str| -> Arc<Restore> {
        Arc::new(from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: {{ name: {name}, namespace: media, creationTimestamp: "2026-09-01T00:00:00Z" }}
spec: {{ source: {{ snapshotRef: {{ name: s }} }}, target: {{ pvcRef: {{ name: data }} }} }}
status:
  phase: {phase}
{status}
"#
        )))
    };
    let condition = |kind: &str, status: &str, at: &str| {
        format!(
            "  conditions: [{{ type: {kind}, status: \"{status}\", reason: R, message: m, \
             lastTransitionTime: \"{at}\" }}]"
        )
    };
    let all = vec![
        restore(
            "failed-weeks-ago",
            "Failed",
            &condition("Stalled", "True", "2026-09-01T01:00:00Z"),
        ),
        restore(
            "failed-today",
            "Failed",
            &condition("Stalled", "True", "2026-10-08T10:00:00Z"),
        ),
        restore(
            "completed-today",
            "Completed",
            &condition("Ready", "True", "2026-10-08T10:00:00Z"),
        ),
        restore(
            "recorded-weeks-ago",
            "Completed",
            "  timing: { endTime: \"2026-09-01T01:00:00Z\" }",
        ),
        restore("undated", "Failed", ""),
        restore("still-waiting", "Pending", ""),
        restore("newer-operator", "Teleporting", ""),
    ];
    let now: DateTime<Utc> = "2026-10-08T12:00:00Z".parse().unwrap();
    let names: Vec<_> = current_restores(&all, now, 24)
        .filter_map(|r| r.metadata.name.clone())
        .collect();
    assert_eq!(
        names,
        [
            "failed-today",
            "completed-today",
            "still-waiting",
            "newer-operator"
        ],
        "an undated failure counts from its creation"
    );
}

/// Doctor, the policy's own row and the overview's attention list all report a
/// failed last run, so the policy's health must not say `Healthy` beside them.
#[test]
fn a_policy_whose_last_run_failed_is_failed_until_a_run_succeeds() {
    let policy = |last_run: &str, suspend: bool| -> SnapshotPolicy {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: {{ name: nightly, namespace: media }}
spec:
  repository: {{ kind: Repository, name: nas }}
  sources: [{{ pvc: {{ name: data }} }}]
  suspend: {suspend}
status:
  conditions:
    - type: LastRunSucceeded
      status: "{last_run}"
      reason: Run
      message: the latest completed run
      lastTransitionTime: "2026-10-08T00:00:00Z"
"#
        ))
    };
    let nas = everywhere(&["Repository/media/nas"]);
    for (last_run, health) in [
        ("False", Health::Failed),
        ("True", Health::Healthy),
        ("Unknown", Health::Healthy),
    ] {
        assert_eq!(policy_health(&policy(last_run, false), &nas), health);
    }
    assert_eq!(
        policy_health(&policy("False", true), &nas),
        Health::Suspended
    );
}

#[test]
fn policies_schedules_and_maintenance_bucket_on_their_facts() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
  suspend: true
"#,
    );
    let nas = everywhere(&["Repository/media/nas"]);
    assert_eq!(policy_health(&policy, &nas), Health::Suspended);
    let mut running = policy.clone();
    running.spec.suspend = false;
    assert_eq!(policy_health(&running, &nas), Health::Healthy);
    assert_eq!(
        policy_health(&running, &everywhere(&[])),
        Health::Failed,
        "its repository does not exist, so it backs up nowhere"
    );

    let schedule: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly-cron, namespace: media }
spec: { policyRef: { name: nightly }, schedule: { cron: "0 2 * * *" } }
status: { consecutiveFailures: 2 }
"#,
    );
    assert_eq!(schedule_health(&schedule), Health::Failed);

    let maintenance: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas-maint, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/media/nas }
status: { quick: { consecutiveFailures: 0 } }
"#,
    );
    assert_eq!(
        maintenance_health(&maintenance),
        Health::Healthy,
        "a full track that has never run is a loud card fact, not a tile failure"
    );
}

fn forbidden() -> kopiur_ops::OpsError {
    kopiur_ops::OpsError::Forbidden {
        verb: "list",
        resource: "repositoryreplications",
        scope: " in namespace media".into(),
        source: Box::new(kube::Error::Api(
            kube::core::Status::failure("denied", "Forbidden")
                .with_code(403)
                .into(),
        )),
    }
}

#[test]
fn a_kind_the_caller_may_not_list_is_refused_not_a_failure_of_the_whole() {
    let listed: Result<Vec<Arc<Snapshot>>, _> = Err(forbidden());
    let t = tally_or_refused(ObjectKind::RepositoryReplication, listed, |_| {
        Health::Healthy
    })
    .expect("a refusal is a tally, not an error");
    assert_eq!(t.kind, ObjectKind::RepositoryReplication);
    assert!(t.refused);
    assert_eq!(t.total, 0);
    assert!(t.by_health.is_empty());
}

#[test]
fn a_kind_that_lists_is_counted_and_not_refused() {
    let listed = Ok(vec![snap("a", "Succeeded", "2026-01-01T00:00:00Z")]);
    let t = tally_or_refused(ObjectKind::Snapshot, listed, |s| snapshot_health(s)).expect("listed");
    assert!(!t.refused);
    assert_eq!(t.total, 1);
}

#[test]
fn any_other_failure_still_fails_the_overview() {
    let listed: Result<Vec<Arc<Snapshot>>, _> = Err(kopiur_ops::OpsError::KindNotInstalled {
        kind: "Snapshot",
        source: Box::new(kube::Error::Api(
            kube::core::Status::failure("missing", "NotFound")
                .with_code(404)
                .into(),
        )),
    });
    assert!(tally_or_refused(ObjectKind::Snapshot, listed, |_| Health::Healthy).is_err());
}

#[test]
fn tally_orders_worst_first_and_omits_zero_buckets() {
    let t = kind_tally(
        ObjectKind::Snapshot,
        [
            Health::Healthy,
            Health::Failed,
            Health::Healthy,
            Health::Unknown,
        ],
    );
    assert_eq!(t.kind, ObjectKind::Snapshot);
    assert_eq!(t.total, 4);
    assert_eq!(
        t.by_health,
        vec![
            HealthCount {
                health: Health::Failed,
                count: 1
            },
            HealthCount {
                health: Health::Unknown,
                count: 1
            },
            HealthCount {
                health: Health::Healthy,
                count: 2
            },
        ]
    );
    assert_eq!(kind_tally::<Health>(ObjectKind::Restore, []).total, 0);
}

#[test]
fn snapshots_outside_the_window_are_not_counted() {
    let now: DateTime<Utc> = "2026-10-08T12:00:00Z".parse().unwrap();
    let all = vec![
        snap("recent", "Succeeded", "2026-10-08T10:00:00Z"),
        snap("old", "Succeeded", "2026-10-07T06:00:00Z"),
    ];
    let names: Vec<_> = within_window(&all, now, 24)
        .filter_map(|s| s.metadata.name.clone())
        .collect();
    assert_eq!(names, ["recent"]);
}
