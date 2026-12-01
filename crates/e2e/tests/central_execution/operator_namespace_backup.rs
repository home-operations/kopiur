//! A central backup runs in the operator namespace and cleans up after itself.

use super::*;

#[tokio::test]
#[ignore = "requires the e2e harness + the CSI snapshot stack (mise run //crates/e2e:snapshot-stack)"]
async fn central_backup_runs_in_the_operator_namespace_and_cleans_up() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS).await {
        return;
    }
    ensure_namespace(&client, WORKLOAD_NS)
        .await
        .expect("workload namespace");

    let src = "e2e-central-src";
    let policy = "e2e-central-policy";
    let backup = "e2e-central-backup";
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), WORKLOAD_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), WORKLOAD_NS);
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
    kopiur_e2e::pvc::delete_pvc_and_consumers(&client, WORKLOAD_NS, "e2e-central-restored")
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
    kopiur_e2e::pvc::delete_pvc_and_consumers(&client, WORKLOAD_NS, "e2e-central-restored-new")
        .await
        .expect("clear a previous restored PVC");

    csi_source_with_marker(&client, WORKLOAD_NS, src).await;
    let crepos = central_repository(&client, "e2e-central-repo", "central").await;

    // The premise: an in-namespace mover would have nothing to load here.
    let workload_secrets: Api<Secret> = Api::namespaced(client.clone(), WORKLOAD_NS);
    assert!(
        workload_secrets
            .get_opt(CREDS_SECRET)
            .await
            .expect("read secret")
            .is_none(),
        "the workload namespace must not hold the repository credentials"
    );

    create_idempotent(
        &policies,
        &cr(snapshot_policy_json(
            WORKLOAD_NS,
            policy,
            "ClusterRepository",
            "e2e-central-repo",
            serde_json::json!({
                "copyMethod": "Snapshot",
                "sources": [ { "pvc": { "name": src } } ],
            }),
        )),
        "create SnapshotPolicy",
    )
    .await;
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                WORKLOAD_NS,
                backup,
                policy,
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot");

    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("the centrally executed Snapshot should Succeed");
    let status = status_json(&backups, backup).await;

    // A real kopia snapshot that holds the marker file: not an empty volume,
    // which is what a dropped cross-namespace dataSourceRef would have produced.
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

    // Verification and a pin read only the repository. Start both now, so they
    // run while the rest of the scenario does; they are checked further down.
    policies
        .patch(
            policy,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({
                "spec": { "verification": {
                    "quick": { "schedule": { "cron": "* * * * *" } }
                } }
            })),
        )
        .await
        .expect("patch verification onto the SnapshotPolicy");
    backups
        .patch(
            backup,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "pin": true } })),
        )
        .await
        .expect("pin the Snapshot");
    let policy_uid = policies
        .get(policy)
        .await
        .expect("get SnapshotPolicy")
        .uid()
        .expect("policy uid");

    // The run pinned where its Job lives: the operator namespace.
    assert_eq!(
        status["job"]["namespace"].as_str(),
        Some(E2E_NAMESPACE),
        "status.job.namespace must name the operator namespace: {status}"
    );
    let job_name = status["job"]["name"]
        .as_str()
        .expect("status.job.name")
        .to_string();
    let uid = backups
        .get(backup)
        .await
        .expect("get Snapshot")
        .uid()
        .unwrap();

    // The mover Job is there, marked for this Snapshot, with no owner reference
    // (a cross-namespace one would have had it garbage collected).
    let central_jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let job = central_jobs
        .get(&job_name)
        .await
        .expect("the mover Job must exist in the operator namespace");
    assert_eq!(
        job.labels().get("kopiur.home-operations.com/snapshot-uid"),
        Some(&uid),
        "the central Job must carry the Snapshot's UID"
    );
    assert!(
        job.owner_references().is_empty(),
        "a central Job must not carry an owner reference"
    );

    // Nothing ran in the workload namespace, and no Secret was copied into it.
    let workload_jobs: Api<Job> = Api::namespaced(client.clone(), WORKLOAD_NS);
    assert!(
        workload_jobs
            .list(&ListParams::default())
            .await
            .expect("list jobs")
            .items
            .is_empty(),
        "no Job may be created in the workload namespace"
    );
    let workload_pods: Api<Pod> = Api::namespaced(client.clone(), WORKLOAD_NS);
    assert!(
        workload_pods
            .list(&ListParams::default())
            .await
            .expect("list pods")
            .items
            .is_empty(),
        "no pod may run in the workload namespace"
    );
    let copied: Vec<String> = workload_secrets
        .list(&ListParams::default())
        .await
        .expect("list secrets")
        .items
        .iter()
        .map(ResourceExt::name_any)
        .collect();
    assert!(
        copied.is_empty(),
        "no Secret may be projected into the workload namespace, found {copied:?}"
    );

    // The mover's only foothold there: a RoleBinding to the status-only role,
    // for a ServiceAccount that lives in the operator namespace.
    let bindings: Api<RoleBinding> = Api::namespaced(client.clone(), WORKLOAD_NS);
    let central_binding = bindings
        .list(&ListParams::default())
        .await
        .expect("list rolebindings")
        .items
        .into_iter()
        .find(|rb| rb.role_ref.name.ends_with("-central-mover"))
        .expect("a RoleBinding to the central mover role");
    let subject = &central_binding.subjects.as_ref().expect("subjects")[0];
    assert_eq!(subject.namespace.as_deref(), Some(E2E_NAMESPACE));

    // Every transient object is reaped: the staged PVC in the operator namespace,
    // and the VolumeSnapshot + ReferenceGrant beside the source.
    let central_pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let staged_pvc = status["staged"]["pvcName"]
        .as_str()
        .expect("status.staged.pvcName")
        .to_string();
    assert_eq!(staged_pvc, format!("{job_name}-src"));
    wait_until(
        "central staged PVC reaped",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(central_pvcs
                .get_opt(&staged_pvc)
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the staged PVC should be cleaned up after the backup succeeds");
    let snapshots = volume_snapshots(&client, WORKLOAD_NS);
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
    let grants = reference_grants(&client, WORKLOAD_NS);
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

    // --- Restore, also from outside the workload namespace -------------------
    //
    // A populator Restore: the mover fills a prime PVC in the OPERATOR
    // namespace, and its volume is then handed to the PVC that claims the
    // Restore. The workload namespace still holds no credentials, so a mover
    // there could not have read the repository at all.
    let restore = "e2e-central-restore";
    let claim = "e2e-central-restored";
    let reader = "e2e-central-restored-reader";
    let restores: Api<Restore> = Api::namespaced(client.clone(), WORKLOAD_NS);
    let workload_pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), WORKLOAD_NS);
    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": restore, "namespace": WORKLOAD_NS },
                "spec": {
                    "repository": { "kind": "ClusterRepository", "name": "e2e-central-repo" },
                    "source": { "snapshotRef": { "name": backup } },
                    "target": { "populator": {} },
                },
            })),
        )
        .await
        .expect("create Restore");
    workload_pvcs
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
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
            })),
        )
        .await
        .expect("create the claiming PVC");

    wait_phase(&restores, restore, "Completed")
        .await
        .expect("the centrally executed Restore should Complete");
    let restore_status = status_json(&restores, restore).await;
    assert_eq!(
        restore_status["execution"]["namespace"].as_str(),
        Some(E2E_NAMESPACE),
        "status.execution.namespace must name the operator namespace: {restore_status}"
    );
    let restore_obj = restores.get(restore).await.expect("get Restore");
    assert!(
        restore_obj
            .finalizers()
            .iter()
            .any(|f| f == kopiur_api::consts::RESTORE_CENTRAL_CLEANUP_FINALIZER),
        "a central Restore must carry the cleanup finalizer"
    );
    let restore_uid = restore_obj.uid().unwrap();

    // The restore mover never ran here, and still no Secret was copied in.
    assert!(
        workload_jobs
            .list(&ListParams::default())
            .await
            .expect("list jobs")
            .items
            .is_empty(),
        "no restore Job may be created in the workload namespace"
    );
    assert!(
        workload_secrets
            .list(&ListParams::default())
            .await
            .expect("list secrets")
            .items
            .is_empty(),
        "no Secret may be projected into the workload namespace for the restore"
    );

    // The claiming PVC holds the data that was backed up.
    let workload_pod_api: Api<Pod> = Api::namespaced(client.clone(), WORKLOAD_NS);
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
                &[(claim, "/mnt")],
            ),
        )
        .await
        .expect("create the reader pod");
    kopiur_e2e::wait::pod_succeeded(&client, WORKLOAD_NS, reader)
        .await
        .expect("the restored PVC must hold the marker file");

    // The prime PVC and the mover Job were in the operator namespace, marked
    // with the Restore's UID, and are gone once the volume is handed over.
    let restore_selector = format!("kopiur.home-operations.com/restore-uid={restore_uid}");
    let by_restore = ListParams::default().labels(&restore_selector);
    wait_until(
        "central restore artifacts reaped",
        default_timeout(),
        poll_interval(),
        || async {
            let jobs = central_jobs.list(&by_restore).await?.items.len();
            let primes = central_pvcs.list(&by_restore).await?.items.len();
            Ok((jobs == 0 && primes == 0).then_some(()))
        },
    )
    .await
    .expect("the central prime PVC and mover Job should be cleaned up");

    // Deleting the Restore runs its finalizer and releases it.
    let _ = workload_pod_api
        .delete(reader, &DeleteParams::default())
        .await;
    restores
        .delete(restore, &DeleteParams::default())
        .await
        .expect("delete Restore");
    wait_until(
        "Restore gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(restores.get_opt(restore).await?.is_none().then_some(())) },
    )
    .await
    .expect("the Restore's cleanup finalizer should release it");
    kopiur_e2e::pvc::delete_pvc_and_consumers(&client, WORKLOAD_NS, claim)
        .await
        .expect("delete the restored PVC");

    // --- Restore into a NEW named PVC (`target.pvc`) --------------------------
    //
    // Nobody authors a claim here. The operator creates the target PVC as a
    // claim on the Restore, and the same handover fills it. The class binds
    // late (WaitForFirstConsumer) and no pod uses the PVC yet: the central
    // mover pod is the first consumer of the temporary volume, exactly as an
    // in-namespace `target.pvc` restore's mover is of the target.
    let new_restore = "e2e-central-restore-new";
    let new_pvc = "e2e-central-restored-new";
    let new_reader = "e2e-central-restored-new-reader";
    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": new_restore, "namespace": WORKLOAD_NS },
                "spec": {
                    "repository": { "kind": "ClusterRepository", "name": "e2e-central-repo" },
                    "source": { "snapshotRef": { "name": backup } },
                    "target": { "pvc": {
                        "name": new_pvc,
                        "storageClassName": CSI_STORAGE_CLASS_WFFC,
                        "capacity": "64Mi",
                    } },
                },
            })),
        )
        .await
        .expect("create the target.pvc Restore");
    wait_phase(&restores, new_restore, "Completed")
        .await
        .expect("the central target.pvc Restore should Complete");
    let new_status = status_json(&restores, new_restore).await;
    assert_eq!(
        new_status["execution"]["namespace"].as_str(),
        Some(E2E_NAMESPACE),
        "a target.pvc restore of a Central repository must run centrally: {new_status}"
    );
    let created = workload_pvcs
        .get(new_pvc)
        .await
        .expect("the operator creates the target PVC");
    let claim_ref = created
        .spec
        .as_ref()
        .and_then(|s| s.data_source_ref.as_ref())
        .expect("the target PVC is created as a claim on the Restore");
    assert_eq!(claim_ref.kind, "Restore");
    assert_eq!(claim_ref.name, new_restore);
    assert!(
        workload_jobs
            .list(&ListParams::default())
            .await
            .expect("list jobs")
            .items
            .is_empty(),
        "no restore Job may be created in the workload namespace for target.pvc"
    );
    assert!(
        workload_secrets
            .list(&ListParams::default())
            .await
            .expect("list secrets")
            .items
            .is_empty(),
        "no Secret may be projected into the workload namespace for target.pvc"
    );
    workload_pod_api
        .create(
            &PostParams::default(),
            &kopiur_e2e::builders::one_shot_pod(
                WORKLOAD_NS,
                new_reader,
                &[
                    "sh",
                    "-c",
                    &format!("test \"$(cat /mnt/marker.txt)\" = '{MARKER}'"),
                ],
                &[(new_pvc, "/mnt")],
            ),
        )
        .await
        .expect("create the reader pod");
    kopiur_e2e::wait::pod_succeeded(&client, WORKLOAD_NS, new_reader)
        .await
        .expect("the new PVC must hold the marker file");
    let _ = workload_pod_api
        .delete(new_reader, &DeleteParams::default())
        .await;
    restores
        .delete(new_restore, &DeleteParams::default())
        .await
        .expect("delete the target.pvc Restore");
    wait_until(
        "target.pvc Restore gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(restores.get_opt(new_restore).await?.is_none().then_some(())) },
    )
    .await
    .expect("the Restore's cleanup finalizer should release it");
    // The restored data outlives its Restore.
    assert!(
        workload_pvcs
            .get_opt(new_pvc)
            .await
            .expect("read the restored PVC")
            .is_some(),
        "deleting the Restore must not delete the PVC it restored"
    );
    kopiur_e2e::pvc::delete_pvc_and_consumers(&client, WORKLOAD_NS, new_pvc)
        .await
        .expect("delete the restored PVC");

    // --- Verification and pin, also from the operator namespace --------------
    // The workload namespace holds no credentials, so a verify or pin mover
    // there could not even start: these two results prove the central site.
    wait_until(
        "SnapshotPolicy.status.lastVerified is stamped by a central quick verify",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&policies, policy).await;
            Ok(s.get("lastVerified")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|_| ()))
        },
    )
    .await
    .expect("a central quick verify must stamp status.lastVerified");
    let policy_selector = format!("kopiur.home-operations.com/policy-uid={policy_uid}");
    let by_policy = ListParams::default().labels(&policy_selector);
    let verify_jobs = central_jobs
        .list(&by_policy)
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
    wait_until(
        "Snapshot.status.pinned is recorded by a central pin",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&backups, backup).await;
            Ok((s.get("pinned").and_then(|v| v.as_bool()) == Some(true)).then_some(()))
        },
    )
    .await
    .expect("a central pin mover must record status.pinned");
    let stray: Vec<String> = workload_jobs
        .list(&ListParams::default())
        .await
        .expect("list workload Jobs")
        .items
        .iter()
        .map(|j| j.name_any())
        .collect();
    assert!(
        stray.is_empty(),
        "no verify or pin Job may run in the workload namespace: {stray:?}"
    );
    assert!(
        workload_secrets
            .list(&ListParams::default())
            .await
            .expect("list workload Secrets")
            .items
            .is_empty(),
        "verification and the pin must not copy a Secret into the workload namespace"
    );

    // Deleting the Snapshot deletes the central Job: nothing else would, since
    // it has no owner reference.
    backups
        .delete(backup, &DeleteParams::default())
        .await
        .expect("delete Snapshot");
    wait_until(
        "central Job deleted with its Snapshot",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(central_jobs
                .get_opt(&job_name)
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the central mover Job should be deleted with its Snapshot");

    // Deleting the policy deletes its central verify Jobs, for the same reason.
    let _ = policies.delete(policy, &DeleteParams::default()).await;
    wait_until(
        "central verify Jobs deleted with their SnapshotPolicy",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(central_jobs
                .list(&by_policy)
                .await?
                .items
                .is_empty()
                .then_some(()))
        },
    )
    .await
    .expect("the central verify Jobs should be deleted with their SnapshotPolicy");
    let _ = crepos
        .delete("e2e-central-repo", &DeleteParams::default())
        .await;
    kopiur_e2e::pvc::delete_pvc_and_consumers(&client, WORKLOAD_NS, src)
        .await
        .expect("delete the source PVC");
}
