//! A staged claim is kept until its volume is detached.

use super::*;

/// DETACH BEFORE DELETE (#784): the staged claim is deleted only once no
/// `VolumeAttachment` names its PV.
///
/// The CSI provisioner refuses to delete a volume that a `VolumeAttachment` still
/// names, and logs a `VolumeFailedDelete` Warning on the PV for every attempt. The
/// operator used to delete the staged claim the moment the mover pod was gone, while
/// the detach was still running, so every staged backup left those warnings behind.
///
/// A real detach finishes in a second or two, which no test can observe reliably. So
/// this plants a `VolumeAttachment` that names the staged PV with an attacher nobody
/// serves: it stays until the test deletes it. While it exists the claim must stay,
/// undeleted and stamped with the start of the wait, and the `VolumeSnapshot` behind
/// it must stay too. Once it is gone the claim goes.
///
/// Before the fix the claim was deleted as soon as the backup succeeded, so the first
/// wait below fails on it.
#[tokio::test]
#[ignore = "requires the e2e harness + the CSI snapshot stack (mise run //crates/e2e:snapshot-stack)"]
async fn a_staged_claim_is_kept_until_its_volume_is_detached() {
    use k8s_openapi::api::storage::v1::VolumeAttachment;
    use std::time::Duration;

    /// The operator's mark on a claim whose deletion waits for the detach
    /// (`DETACH_WAIT_STARTED_ANNOTATION` in the controller).
    const DETACH_WAIT_STARTED: &str = "kopiur.home-operations.com/detach-wait-started";
    const PLANTED: &str = "e2e-cm-detach-planted";

    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    let scs: Api<StorageClass> = Api::all(client.clone());
    assert!(
        scs.get_opt(CSI_STORAGE_CLASS)
            .await
            .expect("list storageclasses")
            .is_some(),
        "storageclass {CSI_STORAGE_CLASS} not found — run `mise run //crates/e2e:snapshot-stack` \
         (or set KOPIUR_E2E_SKIP_SNAPSHOT_STACK=1 only for shards excluding copy_methods.rs)"
    );

    ensure_repo(&client, "copymethod-detach").await;
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let attachments: Api<VolumeAttachment> = Api::all(client.clone());
    // A leftover from an aborted run would hold this run's wait for nothing.
    let _ = attachments.delete(PLANTED, &DeleteParams::default()).await;

    let src = "e2e-cm-detach-src";
    pvcs.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": { "name": src, "namespace": E2E_NAMESPACE },
            "spec": {
                "accessModes": ["ReadWriteOnce"],
                "storageClassName": CSI_STORAGE_CLASS,
                "resources": { "requests": { "storage": "64Mi" } },
            },
        })),
    )
    .await
    .expect("create CSI source PVC");
    pods.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": "e2e-cm-detach-seed", "namespace": E2E_NAMESPACE },
            "spec": {
                "restartPolicy": "Never",
                "containers": [{
                    "name": "seed", "image": kopiur_e2e::consts::BUSYBOX_IMAGE,
                    "imagePullPolicy": "IfNotPresent",
                    "command": ["sh", "-c", "echo kopiur-detach > /data/marker.txt"],
                    "volumeMounts": [{ "name": "d", "mountPath": "/data" }],
                }],
                "volumes": [{ "name": "d", "persistentVolumeClaim": { "claimName": src } }],
            },
        })),
    )
    .await
    .expect("create seed pod");
    wait_until(
        "CSI source PVC Bound",
        default_timeout(),
        poll_interval(),
        || async {
            let bound = pvcs
                .get_opt(src)
                .await?
                .and_then(|p| p.status.and_then(|s| s.phase))
                .as_deref()
                == Some("Bound");
            Ok(bound.then_some(()))
        },
    )
    .await
    .expect("source PVC should bind");

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                "e2e-cm-detach-repo",
                "copymethod-detach",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Repository");
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-cm-detach-policy",
                "Repository",
                "e2e-cm-detach-repo",
                serde_json::json!({
                    "copyMethod": "Snapshot",
                    "sources": [ { "pvc": { "name": src } } ],
                }),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-cm-detach-backup",
                "e2e-cm-detach-policy",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot");

    // The staged claim binds before the mover Job is created, so the PV is known
    // while the mover has yet to start. Poll fast: the attachment must be in place
    // before the backup finishes and the cleanup looks for one.
    let staged_pvc = "e2e-cm-detach-backup-src";
    let staged_pv = wait_until(
        "staged PVC bound to a PV",
        default_timeout(),
        Duration::from_millis(250),
        || async {
            Ok(pvcs
                .get_opt(staged_pvc)
                .await?
                .and_then(|p| p.spec.and_then(|s| s.volume_name))
                .filter(|v| !v.is_empty()))
        },
    )
    .await
    .expect("the staged PVC should bind");
    attachments
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "storage.k8s.io/v1", "kind": "VolumeAttachment",
                "metadata": { "name": PLANTED },
                "spec": {
                    // No external-attacher watches this name, so nothing ever
                    // removes the object but this test.
                    "attacher": "nobody.e2e.kopiur.invalid",
                    "nodeName": "e2e-no-such-node",
                    "source": { "persistentVolumeName": staged_pv },
                },
            })),
        )
        .await
        .expect("plant a VolumeAttachment naming the staged PV");

    wait_phase(&backups, "e2e-cm-detach-backup", "Succeeded")
        .await
        .expect("Snapshot of the CSI-staged source should Succeed");

    // The cleanup finds the attachment and waits. A claim that is deleted here (the
    // behaviour before the fix) ends the wait at once, as a failure.
    let waiting = wait_until(
        "staged PVC marked as waiting for the detach",
        default_timeout(),
        Duration::from_secs(1),
        || async {
            let Some(pvc) = pvcs.get_opt(staged_pvc).await? else {
                return Ok(Some(Err("the staged PVC is gone".to_string())));
            };
            if pvc.metadata.deletion_timestamp.is_some() {
                return Ok(Some(Err("the staged PVC is being deleted".to_string())));
            }
            let stamped = pvc
                .metadata
                .annotations
                .is_some_and(|a| a.contains_key(DETACH_WAIT_STARTED));
            Ok(stamped.then_some(Ok(())))
        },
    )
    .await
    .expect("the cleanup should reach the staged PVC");
    if let Err(why) = waiting {
        panic!("{why} while a VolumeAttachment still names its PV `{staged_pv}` (#784)");
    }

    // It keeps waiting across several cleanup passes (the operator looks again every
    // 5s), and nothing behind the claim runs ahead of it: the VolumeSnapshot stays.
    let vs_name = status_json(&backups, "e2e-cm-detach-backup")
        .await
        .pointer("/staged/volumeSnapshotName")
        .and_then(|v| v.as_str())
        .expect("status.staged names the VolumeSnapshot")
        .to_string();
    for _ in 0..15 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let pvc = pvcs
            .get_opt(staged_pvc)
            .await
            .expect("get staged PVC")
            .expect("the staged PVC stays while its volume is attached");
        assert!(
            pvc.metadata.deletion_timestamp.is_none(),
            "the staged PVC must not be deleted while its volume is attached"
        );
    }
    assert!(
        volume_snapshots(&client)
            .get_opt(&vs_name)
            .await
            .expect("get VolumeSnapshot")
            .is_some(),
        "the VolumeSnapshot `{vs_name}` must outlive the staged PVC"
    );

    // The detach finishes: the claim, and then the VolumeSnapshot, go.
    attachments
        .delete(PLANTED, &DeleteParams::default())
        .await
        .expect("delete the planted VolumeAttachment");
    wait_until(
        "staged PVC reaped after the detach",
        default_timeout(),
        poll_interval(),
        || async { Ok(pvcs.get_opt(staged_pvc).await?.is_none().then_some(())) },
    )
    .await
    .expect("the staged PVC should be deleted once nothing names its PV");
    wait_until(
        "VolumeSnapshot reaped after the detach",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(volume_snapshots(&client)
                .get_opt(&vs_name)
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the VolumeSnapshot should be deleted after the staged PVC");

    // Cleanup.
    let _ = attachments.delete(PLANTED, &DeleteParams::default()).await;
    let _ = backups
        .delete("e2e-cm-detach-backup", &DeleteParams::default())
        .await;
    let _ = policies
        .delete("e2e-cm-detach-policy", &DeleteParams::default())
        .await;
    let _ = repos
        .delete("e2e-cm-detach-repo", &DeleteParams::default())
        .await;
    let _ = pods
        .delete("e2e-cm-detach-seed", &DeleteParams::default())
        .await;
    let _ = pvcs.delete(src, &DeleteParams::default()).await;
}
