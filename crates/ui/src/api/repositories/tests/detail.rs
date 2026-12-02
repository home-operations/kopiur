//! The repository detail: joined policies, replications, schedules and maintenance, sessions, and the not-found problem.

use super::*;

#[test]
fn the_detail_joins_policies_and_replications_by_repository_key() {
    let policy_here: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    // Same repository NAME, different namespace: must not match.
    let policy_elsewhere: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: other, namespace: apps }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let out: SnapshotReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: { name: offsite, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destinationRef: { kind: ClusterRepository, name: shared }
  schedule: { cron: "0 3 * * *" }
"#,
    );
    let into: SnapshotReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: { name: inbound, namespace: media }
spec:
  sourceRef: { kind: ClusterRepository, name: shared }
  destinationRef: { kind: Repository, name: nas }
  schedule: { cron: "0 6 * * *" }
"#,
    );
    let blob: RepositoryReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: RepositoryReplication
metadata: { name: blobsync, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destination: { s3: { bucket: dr } }
  schedule: { cron: "0 5 * * *" }
"#,
    );

    let policies = vec![Arc::new(policy_here), Arc::new(policy_elsewhere)];
    let snapshot_replications = vec![Arc::new(out), Arc::new(into)];
    let repository_replications = vec![Arc::new(blob)];

    let detail = view_detail(
        view_repository(&nas()),
        "Repository/media/nas",
        RepositoryKind::Repository,
        Some("east".into()),
        None,
        None,
        None,
        None,
        &[],
        &policies,
        &snapshot_replications,
        &repository_replications,
        &[],
        &[],
        Vec::new(),
    );

    assert_eq!(
        detail.policies,
        vec![PolicyRef {
            namespace: "media".into(),
            name: "nightly".into()
        }],
        "a same-named repository in another namespace is a different repository"
    );
    // Kind and namespace ride with the name: two replications may share a
    // name across namespaces, and the SPA must not guess which one it is.
    let r = |kind, name: &str| ReplicationRef {
        kind,
        namespace: "media".into(),
        name: name.into(),
    };
    assert_eq!(
        detail.replications_out,
        vec![
            r(ReplicationKind::SnapshotReplication, "offsite"),
            r(ReplicationKind::RepositoryReplication, "blobsync"),
        ]
    );
    assert_eq!(
        detail.replications_in,
        vec![r(ReplicationKind::SnapshotReplication, "inbound")]
    );
    assert_eq!(detail.identity_cluster.as_deref(), Some("east"));
    assert!(detail.maintenance.is_none());
}

/// The "fired by" lane on the repository page: every schedule that fires a
/// policy writing here, whether it names the policy or selects it. A
/// schedule firing a policy that writes elsewhere is not listed.
#[test]
fn the_detail_lists_the_schedules_that_fire_policies_writing_here() {
    let named_policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let gold_policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: gold, namespace: media, labels: { tier: gold } }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: db } }]
"#,
    );
    let elsewhere_policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: archive, namespace: media }
spec:
  repository: { kind: Repository, name: tape }
  sources: [{ pvc: { name: old } }]
"#,
    );
    let schedule = |name: &str, target: &str| -> Arc<SnapshotSchedule> {
        Arc::new(from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: {{ name: {name}, namespace: media }}
spec:
  {target}
  schedule: {{ cron: "0 2 * * *" }}
"#
        )))
    };
    let schedules = vec![
        schedule("nightly-cron", "policyRef: { name: nightly }"),
        schedule(
            "gold-cron",
            "policySelector: { matchLabels: { tier: gold } }",
        ),
        schedule("archive-cron", "policyRef: { name: archive }"),
    ];
    let policies = vec![
        Arc::new(named_policy),
        Arc::new(gold_policy),
        Arc::new(elsewhere_policy),
    ];

    let detail = view_detail(
        view_repository(&nas()),
        "Repository/media/nas",
        RepositoryKind::Repository,
        None,
        None,
        None,
        None,
        None,
        &[],
        &policies,
        &[],
        &[],
        &[],
        &schedules,
        Vec::new(),
    );

    let names: Vec<&str> = detail.schedules.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["gold-cron", "nightly-cron"],
        "sorted, and archive-cron fires a policy writing elsewhere"
    );
}

#[test]
fn maintenance_is_matched_within_the_repositorys_own_namespace() {
    let here: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas-maint, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/media/nas }
"#,
    );
    // A Maintenance for a same-named repository in another namespace.
    let elsewhere: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas-maint, namespace: apps }
spec:
  repository: { kind: Repository, name: nas }
  schedule: { quick: { cron: "0 * * * *" }, full: { cron: "0 4 * * 0" } }
  ownership: { owner: kopiur/apps/nas }
"#,
    );
    let maintenances = vec![Arc::new(elsewhere), Arc::new(here)];
    let found = covering_maintenance(
        &maintenances,
        RepositoryKind::Repository,
        "nas",
        Some("media"),
    )
    .expect("the maintenance in the repository's own namespace covers it");
    assert_eq!(found.metadata.namespace.as_deref(), Some("media"));
}

#[test]
fn a_session_job_becomes_a_reused_session_with_an_expiry() {
    let job: Job = serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": "kopiur-browse-nas-deadbeef", "namespace": "media" },
        "spec": { "activeDeadlineSeconds": 1020 },
        "status": { "startTime": "2026-09-08T10:00:00Z" }
    }))
    .unwrap();
    let info = session_info(&job, test_limits());
    assert_eq!(info.namespace, "media");
    assert_eq!(info.job, "kopiur-browse-nas-deadbeef");
    assert!(
        info.reused,
        "a session the detail screen finds already existed"
    );
    assert_eq!(
        (info.download_max_bytes, info.manifest_max_bytes),
        (7_000, 900),
        "a session listed on the detail screen publishes the same caps the \
             browse endpoints do, so one screen cannot disagree with the other"
    );
    assert_eq!(info.pod, None, "naming the pod is the browse API's job");
    assert_eq!(
        info.expires_at.as_deref(),
        Some("2026-09-08T10:17:00Z"),
        "status.startTime + activeDeadlineSeconds"
    );
}

/// The two `SessionInfo` builders must answer with ONE deadline for one Job.
///
/// They used to disagree twice over — this one measured from
/// `status.startTime`, the browse one from `metadata.creationTimestamp`, in
/// two different RFC 3339 spellings — so the same session counted down
/// differently depending on which screen you were on, and the browse screen
/// (the one a user actually watches) was the one that expired early by the
/// scheduling delay. There is one `session_expiry` now, and this pins the
/// two producers against each other on a Job whose creation and start times
/// deliberately differ.
#[test]
fn both_session_builders_report_the_same_expiry_for_the_same_job() {
    let job: Job = serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": "kopiur-browse-nas-deadbeef",
            "namespace": "media",
            // Two minutes before it started: an implementation reading this
            // instead would answer 10:15:00.
            "creationTimestamp": "2026-09-08T09:58:00Z",
        },
        "spec": { "activeDeadlineSeconds": 1020 },
        "status": { "startTime": "2026-09-08T10:00:00Z" }
    }))
    .unwrap();

    let detail = session_info(&job, test_limits());
    let browse = crate::browse::session_pool::session_info(&job, true, test_limits());

    assert_eq!(
        detail.expires_at, browse.expires_at,
        "one Job, one deadline, whichever screen asked"
    );
    assert_eq!(
        detail.expires_at.as_deref(),
        Some("2026-09-08T10:17:00Z"),
        "and it is measured from status.startTime, not creationTimestamp"
    );
}

#[test]
fn a_session_job_with_no_start_time_has_no_expiry_rather_than_a_guess() {
    let job: Job = serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": "kopiur-browse-nas-deadbeef", "namespace": "media" },
        "spec": { "activeDeadlineSeconds": 1020 }
    }))
    .unwrap();
    assert_eq!(session_info(&job, test_limits()).expires_at, None);
}

#[test]
fn the_not_found_problem_names_the_scope() {
    let err = not_found("Repository", Some("media"), "nas", GONE, "repositories");
    assert_eq!(err.0.status, 404);
    assert!(err.0.what.contains("media"), "got {}", err.0.what);
    assert!(!err.0.fix.is_empty());
}
