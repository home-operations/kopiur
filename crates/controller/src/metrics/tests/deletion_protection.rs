use super::*;
use kopiur_api::common::RepositoryKind;

// --- mass-deletion protection plumbing (M3): outcome enums, gauge label
// mapping, and the deletion-observability counting rule ---

#[test]
fn snapshot_deletion_outcome_labels_are_exhaustive_and_stable() {
    assert_eq!(SnapshotDeletionOutcome::Deleted.as_str(), "deleted");
    assert_eq!(SnapshotDeletionOutcome::Retained.as_str(), "retained");
    assert_eq!(SnapshotDeletionOutcome::Orphaned.as_str(), "orphaned");
    assert_eq!(
        SnapshotDeletionOutcome::CascadeRetained.as_str(),
        "cascade_retained"
    );
}

#[test]
fn batch_job_and_member_outcome_labels_are_stable() {
    assert_eq!(BatchJobOutcome::Succeeded.as_str(), "succeeded");
    assert_eq!(BatchJobOutcome::Failed.as_str(), "failed");
    assert_eq!(BatchMemberOutcome::Deleted.as_str(), "deleted");
    assert_eq!(BatchMemberOutcome::Failed.as_str(), "failed");
}

#[test]
fn repo_gauge_attrs_falls_back_to_the_unknown_bucket_when_unpinned() {
    use opentelemetry::Value;
    let attrs = repo_gauge_attrs(None);
    assert_eq!(attrs[0].value, Value::from("unknown"));
    assert_eq!(attrs[1].value, Value::from("unknown"));
}

#[test]
fn repo_gauge_attrs_labels_by_the_pinned_repository_kind_and_name() {
    use opentelemetry::Value;
    let repo = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("team-a".into()),
    };
    let attrs = repo_gauge_attrs(Some(&repo));
    assert_eq!(attrs[0].value, Value::from("Repository"));
    assert_eq!(attrs[1].value, Value::from("nas".to_string()));

    let crepo = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "shared".into(),
        namespace: None,
    };
    let attrs = repo_gauge_attrs(Some(&crepo));
    assert_eq!(attrs[0].value, Value::from("ClusterRepository"));
    assert_eq!(attrs[1].value, Value::from("shared".to_string()));
}

/// A `Snapshot` mid-deletion: `deletionTimestamp` set, optionally carrying
/// the cleanup finalizer and/or a `DeletionHeld` condition.
fn deleting_snapshot(name: &str, with_finalizer: bool, held: bool) -> Snapshot {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;

    let mut status = serde_json::json!({});
    if held {
        status["conditions"] = serde_json::json!([{
            "type": "DeletionHeld",
            "status": "True",
            "reason": "MassDeletionBreaker",
            "message": "held",
            "lastTransitionTime": "2026-01-01T00:00:00Z",
        }]);
    }
    let mut s = snapshot_cr("ns", name, None, status);
    s.metadata.deletion_timestamp = Some(Time(k8s_openapi::jiff::Timestamp::now()));
    if with_finalizer {
        s.metadata.finalizers = Some(vec![crate::consts::SNAPSHOT_CLEANUP_FINALIZER.to_string()]);
    }
    s
}

#[test]
fn counts_toward_deletion_gauge_requires_both_deletion_timestamp_and_finalizer() {
    assert!(counts_toward_deletion_gauge(&deleting_snapshot(
        "a", true, false
    )));
    // No deletionTimestamp: not deleting at all.
    let mut not_deleting = deleting_snapshot("b", true, false);
    not_deleting.metadata.deletion_timestamp = None;
    assert!(!counts_toward_deletion_gauge(&not_deleting));
    // Deleting but the finalizer already cleared: the deletion path is
    // done, nothing pending.
    assert!(!counts_toward_deletion_gauge(&deleting_snapshot(
        "c", false, false
    )));
}

#[test]
fn deletion_held_reads_only_a_true_deletion_held_condition() {
    assert!(deletion_held(&deleting_snapshot("a", true, true)));
    assert!(!deletion_held(&deleting_snapshot("b", true, false)));
}

#[test]
fn mass_deletion_metrics_register_and_export_under_kopiur_namespace() {
    let m = Metrics::new();
    m.inc_snapshot_deletion("ns", SnapshotDeletionOutcome::Deleted);
    m.inc_snapshot_cascade_retained("ns");
    m.inc_snapshot_policy_cascade_retained("ns");
    m.inc_snapshot_delete_batch_job(BatchJobOutcome::Succeeded);
    m.inc_snapshot_delete_batch_members(BatchMemberOutcome::Deleted, 3);

    let (_, repos, crepos, restores, policies) = empty_stores();
    let snaps = make_store(vec![
        // Held: counts toward both the pending and the held gauge.
        deleting_snapshot("held-1", true, true),
        // Pending but not held: counts toward the pending gauge only.
        deleting_snapshot("pending-1", true, false),
    ]);
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            repositories: repos.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            policies: policies.0,
        },
    );
    assert!(text.contains("kopiur_snapshot_deletions_total"), "{text}");
    assert!(text.contains("outcome=\"deleted\""), "{text}");
    assert!(
        text.contains("kopiur_snapshots_cascade_retained_total"),
        "{text}"
    );
    assert!(
        text.contains("kopiur_snapshots_policy_cascade_retained_total"),
        "{text}"
    );
    assert!(
        text.contains("kopiur_snapshot_delete_batch_jobs_total"),
        "{text}"
    );
    assert!(
        text.contains("kopiur_snapshot_delete_batch_members_total"),
        "{text}"
    );
    assert!(
        text.contains("kopiur_snapshot_deletions_pending_external"),
        "{text}"
    );
    assert!(text.contains("kopiur_snapshot_deletions_held"), "{text}");
    // Unpinned Snapshots fall into the single unknown/unknown bucket.
    assert!(
        text.contains("repo_kind=\"unknown\"") && text.contains("repo_name=\"unknown\""),
        "{text}"
    );
}
