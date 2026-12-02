//! A central backup runs in the operator namespace and cleans up after itself.

use super::*;

mod steps;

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
    steps::clear_previous_attempt(&client, &policies, &backups, policy, backup).await;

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
    steps::assert_snapshot_holds_marker(&status);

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
    steps::wait_backup_transients_reaped(&client, &central_pvcs, &staged_pvc).await;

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
            &cr(steps::central_restore_json(
                restore,
                backup,
                serde_json::json!({ "populator": {} }),
            )),
        )
        .await
        .expect("create Restore");
    workload_pvcs
        .create(
            &PostParams::default(),
            &cr(steps::claiming_pvc_json(claim, restore)),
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

    steps::assert_no_workload_jobs_or_secrets(
        &workload_jobs,
        &workload_secrets,
        "no restore Job may be created in the workload namespace",
        "no Secret may be projected into the workload namespace for the restore",
    )
    .await;

    // The claiming PVC holds the data that was backed up.
    let workload_pod_api: Api<Pod> = Api::namespaced(client.clone(), WORKLOAD_NS);
    steps::assert_pvc_holds_marker(
        &client,
        &workload_pod_api,
        reader,
        claim,
        "the restored PVC must hold the marker file",
    )
    .await;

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
            &cr(steps::central_restore_json(
                new_restore,
                backup,
                serde_json::json!({ "pvc": {
                    "name": new_pvc,
                    "storageClassName": CSI_STORAGE_CLASS_WFFC,
                    "capacity": "64Mi",
                } }),
            )),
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
    steps::assert_no_workload_jobs_or_secrets(
        &workload_jobs,
        &workload_secrets,
        "no restore Job may be created in the workload namespace for target.pvc",
        "no Secret may be projected into the workload namespace for target.pvc",
    )
    .await;
    steps::assert_pvc_holds_marker(
        &client,
        &workload_pod_api,
        new_reader,
        new_pvc,
        "the new PVC must hold the marker file",
    )
    .await;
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
    steps::assert_central_verify_jobs(&central_jobs, &by_policy).await;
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
