use super::*;

/// A batch delete Job in `kopiur-system` created `age_secs` ago covering
/// `members` (the annotation), in `terminal` state (`None` = live). Labelled as
/// the dispatcher labels it unless `managed`/`op` are toggled by mutation.
fn batch_job(name: &str, members: &[&str], age_secs: i64, terminal: Option<bool>) -> Job {
    let labels = BTreeMap::from([
        (MANAGED_BY_LABEL.to_string(), MANAGED_BY_VALUE.to_string()),
        (OP_LABEL.to_string(), OP_SNAPSHOT_DELETE_BATCH.to_string()),
    ]);
    let annotations = BTreeMap::from([(DELETE_MEMBERS_ANNOTATION.to_string(), members.join(","))]);
    let status = terminal.map(|ok| JobStatus {
        conditions: Some(vec![JobCondition {
            type_: if ok {
                "Complete".into()
            } else {
                "Failed".into()
            },
            status: "True".into(),
            ..Default::default()
        }]),
        succeeded: ok.then_some(1),
        ..Default::default()
    });
    Job {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some("kopiur-system".to_string()),
            labels: Some(labels),
            annotations: Some(annotations),
            creation_timestamp: Some(Time(
                k8s_openapi::jiff::Timestamp::from_second(NOW - age_secs).unwrap(),
            )),
            ..Default::default()
        },
        spec: None,
        status,
    }
}

fn job_names(picked: &[&Job]) -> Vec<String> {
    picked.iter().map(|j| j.name_any()).collect()
}

#[test]
fn old_terminal_batch_job_with_all_members_drained_is_swept() {
    let jobs = vec![batch_job("snapdel-x", &["a", "b"], 2 * HOUR, Some(true))];
    // No member holds the finalizer => every member drained => leak.
    let picked = batch_job_sweep_candidates(&jobs, &HashSet::new(), HOUR, NOW);
    assert_eq!(job_names(&picked), vec!["snapdel-x"]);
}

#[test]
fn a_member_still_holding_the_finalizer_spares_the_batch_job() {
    // The delete is still pending for member `b` — never reap the Job out from
    // under it (a succeeded Job not yet observed, or a failed Job about to re-fire).
    let jobs = vec![batch_job("snapdel-x", &["a", "b"], 2 * HOUR, Some(true))];
    let holding: HashSet<String> = ["b".to_string()].into();
    assert!(batch_job_sweep_candidates(&jobs, &holding, HOUR, NOW).is_empty());
}

#[test]
fn a_live_batch_job_is_never_swept() {
    // A live batch is the dispatcher's to poll, whatever the finalizer set.
    let jobs = vec![batch_job("snapdel-live", &["a"], 2 * HOUR, None)];
    assert!(batch_job_sweep_candidates(&jobs, &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn a_young_terminal_batch_job_is_skipped_until_min_age() {
    let jobs = vec![batch_job("snapdel-fresh", &["a"], HOUR - 1, Some(true))];
    assert!(batch_job_sweep_candidates(&jobs, &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn a_failed_batch_job_fully_drained_is_a_leak_too() {
    // A failed Job whose members all eventually succeeded elsewhere (drained) is
    // pure leakage — the backstop reaps it just like a succeeded one.
    let jobs = vec![batch_job("snapdel-failed", &["a"], 2 * HOUR, Some(false))];
    assert_eq!(
        job_names(&batch_job_sweep_candidates(
            &jobs,
            &HashSet::new(),
            HOUR,
            NOW
        )),
        vec!["snapdel-failed"]
    );
}

#[test]
fn a_non_batch_or_unmanaged_job_is_never_swept() {
    // Missing the op label (a different kopiur Job).
    let mut not_batch = batch_job("restore-x", &["a"], 2 * HOUR, Some(true));
    not_batch.metadata.labels.as_mut().unwrap().remove(OP_LABEL);
    assert!(batch_job_sweep_candidates(&[not_batch], &HashSet::new(), HOUR, NOW).is_empty());
    // Missing managed-by (defense in depth against an unfiltered list).
    let mut unmanaged = batch_job("snapdel-y", &["a"], 2 * HOUR, Some(true));
    unmanaged
        .metadata
        .labels
        .as_mut()
        .unwrap()
        .remove(MANAGED_BY_LABEL);
    assert!(batch_job_sweep_candidates(&[unmanaged], &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn finalizer_holding_snapshot_uids_selects_only_finalizer_bearers() {
    use kopiur_api::snapshot::SnapshotSpec;
    let mk = |name: &str, uid: &str, has_finalizer: bool| {
        let mut s = Snapshot::new(
            name,
            SnapshotSpec {
                repository: None,
                source: None,
                policy_ref: None,
                tags: None,
                failure_policy: None,
                deletion_policy: None,
                on_schedule_delete: None,
                pin: false,
                mover: None,
                description: None,
            },
        );
        s.metadata.uid = Some(uid.to_string());
        if has_finalizer {
            s.metadata.finalizers = Some(vec![SNAPSHOT_CLEANUP_FINALIZER.to_string()]);
        }
        s
    };
    let snaps = vec![mk("a", "uid-a", true), mk("b", "uid-b", false)];
    let holding = crate::snapshot::finalizer_holding_snapshot_uids(&snaps);
    assert_eq!(holding, HashSet::from(["uid-a".to_string()]));
    // The dispatcher's reflector-store shape (`Arc<Snapshot>`) reads the same.
    let store: Vec<std::sync::Arc<Snapshot>> = snaps.into_iter().map(std::sync::Arc::new).collect();
    assert_eq!(
        crate::snapshot::finalizer_holding_snapshot_uids(&store),
        holding
    );
}

#[test]
fn terminal_snapshot_uids_is_the_finished_run_set_not_the_terminal_phase_set() {
    use kopiur_api::snapshot::{SnapshotSpec, SnapshotStatus};
    let mk = |uid: &str, phase: Option<SnapshotPhase>| {
        let mut s = Snapshot::new(
            uid,
            SnapshotSpec {
                repository: None,
                source: None,
                policy_ref: None,
                tags: None,
                failure_policy: None,
                deletion_policy: None,
                on_schedule_delete: None,
                pin: false,
                mover: None,
                description: None,
            },
        );
        s.metadata.uid = Some(uid.to_string());
        s.status = Some(SnapshotStatus {
            phase,
            ..Default::default()
        });
        s
    };
    let snaps = vec![
        mk("uid-succeeded", Some(SnapshotPhase::Succeeded)),
        mk("uid-failed", Some(SnapshotPhase::Failed)),
        // `Unchanged` MUST be in the set, or a frequent schedule over static
        // data leaks one projected Secret per deduped run, forever (#240).
        mk("uid-unchanged", Some(SnapshotPhase::Unchanged)),
        mk("uid-pending", Some(SnapshotPhase::Pending)),
        mk("uid-running", Some(SnapshotPhase::Running)),
        mk("uid-deleting", Some(SnapshotPhase::Deleting)),
        // Deliberately EXCLUDED even though `SnapshotPhase::is_terminal()`
        // says `Discovered` is terminal: a catalog row never had a mover run
        // and so never had a credential copy to reap. This assertion is the
        // guard against "simplifying" the match into `is_terminal()`.
        mk("uid-discovered", Some(SnapshotPhase::Discovered)),
        // A phase written by a NEWER operator: never reap a credential a
        // still-live run might need.
        mk(
            "uid-future",
            Some(SnapshotPhase::Unknown("Quiescing".into())),
        ),
        mk("uid-nostatus", None),
    ];
    assert_eq!(
        terminal_snapshot_uids(&snaps),
        HashSet::from([
            "uid-succeeded".to_string(),
            "uid-failed".to_string(),
            "uid-unchanged".to_string(),
        ])
    );
}

/// The result goes first: after its Job is gone, nothing leads to it any more. A
/// `ConfigMap` that only has the same name is not ours to delete.
#[tokio::test]
async fn a_swept_batch_job_takes_its_result_along() {
    let ours = serde_json::json!({
        MANAGED_BY_LABEL: MANAGED_BY_VALUE, OP_LABEL: OP_SNAPSHOT_DELETE_BATCH });
    let other_op = serde_json::json!({ MANAGED_BY_LABEL: MANAGED_BY_VALUE });
    let result = "DELETE /api/v1/namespaces/kopiur-system/configmaps/snapdel-nas";
    let job = "DELETE /apis/batch/v1/namespaces/kopiur-system/jobs/snapdel-nas";
    for (labels, deleted) in [
        (Some(ours), vec![result, job]),
        (Some(other_op), vec![job]),
        (Some(serde_json::json!({})), vec![job]),
        (None, vec![job]),
    ] {
        let report = labels.as_ref().map(|labels| {
            serde_json::json!({ "apiVersion": "v1", "kind": "ConfigMap", "metadata": {
                "name": "snapdel-nas", "namespace": "kopiur-system", "uid": "uid-cm",
                "labels": labels } })
        });
        let objects = report.map(|cm| ("configmaps", cm)).into_iter().collect();
        let (ctx, writes) = crate::test_fixtures::recording_context(objects);
        let leaked = batch_job("snapdel-nas", &["uid-a"], 7200, Some(true));
        super::super::batch_jobs::delete_batch_job_victims(&ctx.client, vec![&leaked]).await;
        let writes = writes.lock().unwrap();
        let seen: Vec<String> = writes.iter().map(|(m, p, _)| format!("{m} {p}")).collect();
        assert_eq!(seen, deleted, "{labels:?}");
    }
}
