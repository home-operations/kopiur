use super::*;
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
        Health::Unknown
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

    use kopiur_api::{RepositoryReplicationPhase as R, SnapshotReplicationPhase as S};
    assert_eq!(
        repository_replication_health(Some(&R::Suspended)),
        Health::Suspended
    );
    assert_eq!(repository_replication_health(None), Health::Unknown);
    assert_eq!(
        snapshot_replication_health(Some(&S::Replicating)),
        Health::Pending
    );
    assert_eq!(
        snapshot_replication_health(Some(&S::Unknown("Mirroring".into()))),
        Health::Unknown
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
    assert_eq!(policy_health(&policy), Health::Suspended);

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
    assert_eq!(kind_tally(ObjectKind::Restore, []).total, 0);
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
