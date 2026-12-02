//! Steps of the operator-namespace backup scenario, extracted so the scenario
//! reads as its phases. Each helper issues exactly the calls, waits and
//! assertions the inline code did, in the same order.

use super::*;

/// Clear what a previous attempt of this test left behind: its Snapshot,
/// SnapshotPolicy, both Restores and both restored PVCs.
pub(super) async fn clear_previous_attempt(
    client: &Client,
    policies: &Api<SnapshotPolicy>,
    backups: &Api<Snapshot>,
    policy: &str,
    backup: &str,
) {
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    wait_until(
        "previous Snapshot gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(backups.get_opt(backup).await?.is_none().then_some(())) },
    )
    .await
    .expect("a previous Snapshot must clear");
    let _ = policies.delete(policy, &DeleteParams::default()).await;
    // A retry of this test finds the previous attempt's restore objects.
    let stale_restores: Api<Restore> = Api::namespaced(client.clone(), WORKLOAD_NS);
    let _ = stale_restores
        .delete("e2e-central-restore", &DeleteParams::default())
        .await;
    wait_until(
        "previous Restore gone",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(stale_restores
                .get_opt("e2e-central-restore")
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("a previous Restore must clear");
    kopiur_e2e::pvc::delete_pvc_and_consumers(client, WORKLOAD_NS, "e2e-central-restored")
        .await
        .expect("clear a previous restored PVC");
    let _ = stale_restores
        .delete("e2e-central-restore-new", &DeleteParams::default())
        .await;
    wait_until(
        "previous target.pvc Restore gone",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(stale_restores
                .get_opt("e2e-central-restore-new")
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("a previous Restore must clear");
    kopiur_e2e::pvc::delete_pvc_and_consumers(client, WORKLOAD_NS, "e2e-central-restored-new")
        .await
        .expect("clear a previous restored PVC");
}

/// A real kopia snapshot that holds the marker file: not an empty volume,
/// which is what a dropped cross-namespace dataSourceRef would have produced.
pub(super) fn assert_snapshot_holds_marker(status: &serde_json::Value) {
    let snap_id = status["snapshot"]["kopiaSnapshotID"].as_str().unwrap_or("");
    assert!(!snap_id.is_empty(), "no kopia snapshot id: {status}");
    // `sizeBytes` is the snapshot's total size, so it holds on a retry of this
    // test too, when kopia finds the marker already in the repository.
    let stats = &status["stats"];
    let files: i64 = ["filesNew", "filesModified", "filesUnchanged"]
        .iter()
        .map(|k| stats[*k].as_i64().unwrap_or(0))
        .sum();
    assert!(
        files >= 1,
        "the snapshot must contain the marker file: {status}"
    );
    assert!(
        stats["sizeBytes"].as_i64().unwrap_or(0) >= MARKER.len() as i64,
        "the snapshot must contain the marker's bytes: {status}"
    );
}

/// Every transient object of the backup is reaped: the staged PVC in the
/// operator namespace, and the VolumeSnapshot + ReferenceGrant beside the source.
pub(super) async fn wait_backup_transients_reaped(
    client: &Client,
    central_pvcs: &Api<PersistentVolumeClaim>,
    staged_pvc: &str,
) {
    wait_until(
        "central staged PVC reaped",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(central_pvcs
                .get_opt(staged_pvc)
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the staged PVC should be cleaned up after the backup succeeds");
    let snapshots = volume_snapshots(client, WORKLOAD_NS);
    wait_until(
        "VolumeSnapshot reaped",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(snapshots
                .list(&ListParams::default())
                .await?
                .items
                .is_empty()
                .then_some(()))
        },
    )
    .await
    .expect("the VolumeSnapshot should be cleaned up");
    let grants = reference_grants(client, WORKLOAD_NS);
    wait_until(
        "ReferenceGrant reaped",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(grants
                .list(&ListParams::default())
                .await?
                .items
                .is_empty()
                .then_some(()))
        },
    )
    .await
    .expect("the ReferenceGrant should be cleaned up");
}

/// A Restore of `backup` from the central ClusterRepository into `target`.
pub(super) fn central_restore_json(
    name: &str,
    backup: &str,
    target: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": WORKLOAD_NS },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": "e2e-central-repo" },
            "source": { "snapshotRef": { "name": backup } },
            "target": target,
        },
    })
}

/// A PVC in the workload namespace that claims the populator Restore `restore`.
pub(super) fn claiming_pvc_json(claim: &str, restore: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": { "name": claim, "namespace": WORKLOAD_NS },
        "spec": {
            "accessModes": ["ReadWriteOnce"],
            "storageClassName": CSI_STORAGE_CLASS,
            "resources": { "requests": { "storage": "64Mi" } },
            "dataSourceRef": {
                "apiGroup": "kopiur.home-operations.com",
                "kind": "Restore",
                "name": restore,
            },
        },
    })
}

/// No Job ran in the workload namespace and no Secret was copied into it.
pub(super) async fn assert_no_workload_jobs_or_secrets(
    workload_jobs: &Api<Job>,
    workload_secrets: &Api<Secret>,
    jobs_msg: &str,
    secrets_msg: &str,
) {
    assert!(
        workload_jobs
            .list(&ListParams::default())
            .await
            .expect("list jobs")
            .items
            .is_empty(),
        "{jobs_msg}"
    );
    assert!(
        workload_secrets
            .list(&ListParams::default())
            .await
            .expect("list secrets")
            .items
            .is_empty(),
        "{secrets_msg}"
    );
}

/// A one-shot reader pod mounting `pvc` must find the backed-up marker file.
pub(super) async fn assert_pvc_holds_marker(
    client: &Client,
    workload_pod_api: &Api<Pod>,
    reader: &str,
    pvc: &str,
    expect_msg: &str,
) {
    workload_pod_api
        .create(
            &PostParams::default(),
            &kopiur_e2e::builders::one_shot_pod(
                WORKLOAD_NS,
                reader,
                &[
                    "sh",
                    "-c",
                    &format!("test \"$(cat /mnt/marker.txt)\" = '{MARKER}'"),
                ],
                &[(pvc, "/mnt")],
            ),
        )
        .await
        .expect("create the reader pod");
    kopiur_e2e::wait::pod_succeeded(client, WORKLOAD_NS, reader)
        .await
        .expect(expect_msg);
}

/// The verify Jobs sit in the operator namespace, labelled with the policy UID,
/// and carry no owner reference.
pub(super) async fn assert_central_verify_jobs(central_jobs: &Api<Job>, by_policy: &ListParams) {
    let verify_jobs = central_jobs
        .list(by_policy)
        .await
        .expect("list verify Jobs");
    assert!(
        !verify_jobs.items.is_empty(),
        "the verify Job must be in the operator namespace, labelled with the policy UID"
    );
    for job in &verify_jobs.items {
        assert!(
            job.metadata.owner_references.is_none(),
            "a central verify Job must carry no owner reference: {:?}",
            job.metadata.owner_references
        );
    }
}
