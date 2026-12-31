//! How a Snapshot becomes a row and a detail: status, policy, repository, lineage, browsability and redaction.

use super::*;

#[test]
fn a_row_flattens_the_status_the_table_shows() {
    let snap = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: nightly-1
  namespace: media
  labels: { "kopiur.home-operations.com/config": nightly }
spec:
  policyRef: { name: nightly }
  deletionPolicy: Retain
status:
  phase: Succeeded
  origin: scheduled
  pinned: true
  timing: { startTime: "2026-09-08T02:00:00Z", endTime: "2026-09-08T02:04:00Z" }
  snapshot:
    kopiaSnapshotID: k123
    identity: { username: kopiur, hostname: media, sourcePath: /data }
  stats: { sizeBytes: 100, bytesNew: 20, filesNew: 3, filesModified: 2, filesUnchanged: 95, filesFailed: 1 }
  resolved:
    repository: { kind: Repository, name: nas, namespace: media }
"#,
    );
    let row = view_row(&snap, &Default::default());
    assert_eq!(row.namespace, "media");
    assert_eq!(row.name, "nightly-1");
    assert_eq!(row.phase, Some(SnapshotPhaseView::Succeeded));
    assert_eq!(row.origin, Some(OriginView::Scheduled));
    assert_eq!(row.policy.as_deref(), Some("nightly"));
    assert_eq!(row.repository.as_deref(), Some("Repository/media/nas"));
    assert_eq!(row.kopia_snapshot_id.as_deref(), Some("k123"));
    assert_eq!(row.identity.as_deref(), Some("kopiur@media:/data"));
    assert_eq!(row.size_bytes, Some(100));
    assert_eq!(row.files_total, Some(100), "new + modified + unchanged");
    assert_eq!(row.files_failed, Some(1));
    assert!(row.pinned);
    assert_eq!(row.deletion_policy.as_deref(), Some("Retain"));
}

#[test]
fn the_row_names_the_same_policy_the_cli_prints() {
    // `policy_of` is `kopiur_ops`', shared with `kubectl kopiur snapshots`:
    // the spec reference first, the config label second. This endpoint used
    // to have the precedence the other way round, so one row could name two
    // different policies depending on which front end drew it.
    let both = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: adopted-1
  namespace: media
  labels: { "kopiur.home-operations.com/config": relabelled }
spec:
  policyRef: { name: as-written }
status: { phase: Discovered, origin: adopted }
"#,
    );
    assert_eq!(
        view_row(&both, &Default::default()).policy.as_deref(),
        Some("as-written")
    );

    let label_only = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: adopted-2
  namespace: media
  labels: { "kopiur.home-operations.com/config": nightly }
spec: {}
status: { phase: Discovered, origin: adopted }
"#,
    );
    assert_eq!(
        view_row(&label_only, &Default::default()).policy.as_deref(),
        Some("nightly"),
        "an adopted row with no spec reference is named by its label"
    );

    let neither = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: found-1, namespace: media }
spec: {}
status: { phase: Discovered, origin: discovered }
"#,
    );
    assert_eq!(view_row(&neither, &Default::default()).policy, None);
}

#[test]
fn a_discovered_snapshot_takes_its_repository_from_its_owner() {
    let discovered = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: found-1
  namespace: media
  ownerReferences:
    - apiVersion: kopiur.home-operations.com/v1alpha1
      kind: Repository
      name: nas
      uid: abc
      controller: true
spec: {}
status: { phase: Discovered, origin: discovered }
"#,
    );
    assert_eq!(
        view_row(&discovered, &Default::default())
            .repository
            .as_deref(),
        Some("Repository/media/nas"),
        "a discovered row has neither pin, so the ownerReference answers"
    );
}

#[test]
fn lineage_correlates_a_copy_by_its_source_manifest_id() {
    let source = nightly_run("nightly-1", "2026-09-08T02:00:00Z", "Succeeded");
    let copy = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: nightly-1-copy, namespace: media }
spec: {}
status:
  phase: Succeeded
  origin: replicated
  snapshot:
    kopiaSnapshotID: k-different
    identity: { username: kopiur, hostname: media, sourcePath: /data }
  copiedFrom:
    repository: { kind: Repository, name: nas, namespace: media }
    sourceManifestId: k-nightly-1
    startTime: "2026-09-08T02:00:00Z"
"#,
    );
    let siblings = vec![source.clone(), copy.clone()];

    let of_source = view_lineage(&source, &siblings);
    assert_eq!(of_source.copied_from_repository, None);
    assert_eq!(
        of_source.copies,
        vec![SnapshotRefView {
            namespace: "media".into(),
            name: "nightly-1-copy".into()
        }],
        "the source knows what was copied out of it"
    );

    let of_copy = view_lineage(&copy, &siblings);
    assert_eq!(
        of_copy.copied_from_repository.as_deref(),
        Some("Repository/media/nas")
    );
    assert_eq!(of_copy.source_manifest_id.as_deref(), Some("k-nightly-1"));
    assert!(
        of_copy.copies.is_empty(),
        "a copy of a copy would have to record this one's id, and none does"
    );
}

#[test]
fn every_phase_answers_whether_it_can_be_browsed() {
    let cases = [
        ("Succeeded", true),
        ("Discovered", true),
        ("Pending", false),
        ("Running", false),
        ("Failed", false),
        ("Deleting", false),
        ("Unchanged", false),
        ("Quiescing", false),
    ];
    for (phase, expected) in cases {
        let snap = snapshot(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: {{ name: s, namespace: media }}
spec: {{}}
status:
  phase: {phase}
  snapshot:
    kopiaSnapshotID: k1
    identity: {{ username: kopiur, hostname: media, sourcePath: /data }}
"#
        ));
        let (browsable, blocker) = browsability(&snap);
        assert_eq!(browsable, expected, "phase {phase}");
        assert_eq!(
            blocker.is_none(),
            expected,
            "phase {phase} must explain itself when it cannot be browsed"
        );
    }
}

#[test]
fn a_succeeded_snapshot_with_no_manifest_id_is_not_browsable() {
    let snap = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: s, namespace: media }
spec: {}
status: { phase: Succeeded }
"#,
    );
    let (browsable, blocker) = browsability(&snap);
    assert!(!browsable);
    assert!(
        blocker.unwrap().contains("manifest"),
        "the blocker says what is missing, not just 'no'"
    );
}

#[test]
fn the_log_tail_and_failure_message_are_redacted() {
    let leaky = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: failed-1, namespace: media }
spec: {}
status:
  phase: Failed
  logTail: "connecting\nAWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI rejected"
  failure:
    kopiaErrorClass: RepositoryUnreachable
    message: "auth failed: AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI"
    retryRecommended: true
    exitCode: 1
    op: "repository connect"
"#,
    );
    let detail = view_detail(&leaky, &[], None, &[], Utc::now(), &Default::default());
    let joined = detail.log_tail.join("\n");
    assert!(
        !joined.contains("wJalrXUtnFEMI"),
        "a credential quoted back by kopia must not reach the browser: {joined}"
    );
    assert!(
        joined.contains("AWS_SECRET_ACCESS_KEY=***"),
        "the name survives so the user can see WHICH credential was rejected: {joined}"
    );
    let failure = detail.failure.expect("a failed run has failure detail");
    assert!(
        !failure
            .message
            .unwrap_or_default()
            .contains("wJalrXUtnFEMI"),
        "the failure message is redacted too"
    );
    assert_eq!(
        failure.kopia_error_class.as_deref(),
        Some("RepositoryUnreachable")
    );
    assert_eq!(failure.op.as_deref(), Some("repository connect"));
    assert_eq!(failure.retry_recommended, Some(true));
}

#[test]
fn the_detail_lists_the_sources_the_run_actually_covered() {
    let snap = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: nightly-1, namespace: media }
spec: {}
status:
  phase: Succeeded
  timing: { startTime: "2026-09-08T02:00:00Z", endTime: "2026-09-08T02:04:00Z", durationSeconds: 240 }
  snapshot:
    kopiaSnapshotID: k1
    identity: { username: kopiur, hostname: media, sourcePath: /data }
  resolved:
    sources:
      - { pvc: "media/data", sourcePath: "/data" }
      - { pvc: "media/config" }
"#,
    );
    let detail = view_detail(&snap, &[], None, &[], Utc::now(), &Default::default());
    assert_eq!(detail.sources, vec!["/data", "media/config"]);
    assert_eq!(detail.duration_seconds, Some(240));
    assert!(detail.browsable);
    assert_eq!(detail.browse_blocker, None);
    assert!(detail.retention_preview.is_none(), "no policy was resolved");
}
