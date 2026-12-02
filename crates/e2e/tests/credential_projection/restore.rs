//! Projection for restores and populator claims, reaped and re-projected per claim.

use super::*;

/// A `Restore` whose `credentialProjection.enabled = project` decides whether the
/// operator copies the repo's creds into this namespace for the restore mover.
fn restore_json(
    ns: &str,
    name: &str,
    repo: &str,
    backup: &str,
    project: bool,
) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": repo },
            "source": { "snapshotRef": { "name": backup } },
            "target": { "pvcRef": { "name": "e2e-dst" } },
            "credentialProjection": { "enabled": project }
        }
    })
}

/// **Restore projection.** A `Restore` with `credentialProjection.enabled: true`
/// restores a snapshot into the creds-less projection namespace: the operator
/// projects the repo's creds for the restore mover, and the restore Completes. We
/// first run a (projection-on) Snapshot to produce a snapshot to restore.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn projection_enables_restore_in_a_namespace_without_creds() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace (source + dest PVC, no creds)");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), PROJECTION_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), PROJECTION_NS);
    let restores: Api<Restore> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-restore-crepo";
    let cfg = "e2e-proj-restore-cfg";
    let backup = "e2e-proj-restore-backup";
    let restore = "e2e-proj-restore";

    // Repo + a projection-on backup to create a snapshot to restore.
    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-proj-restore")),
        )
        .await
        .expect("create S3 ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(PROJECTION_NS, cfg, crepo, true)),
        )
        .await
        .expect("create SnapshotPolicy with projection");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                PROJECTION_NS,
                backup,
                cfg,
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("seed Snapshot should Succeed");

    // The Restore (projection ON) into the creds-less namespace.
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(PROJECTION_NS, restore, crepo, backup, true)),
        )
        .await
        .expect("create Restore with projection");

    // The operator projects the restore mover's creds (owned by the Restore)...
    assert_projected_owned_by(&client, PROJECTION_NS, "Restore", restore).await;
    // ...and the restore runs to completion using them.
    wait_phase(&restores, restore, "Completed")
        .await
        .expect("Restore using projected credentials should reach Completed");

    // The copy is RECLAIMED once the run is over (#812), exactly as a Snapshot's
    // is. The ownerRef assertion above was always true of a leaking cluster: the
    // copy was owned by a Restore that, for a restore-on-create setup kept in
    // Git, is never deleted.
    wait_restore_creds_reaped(&client, &restores, restore).await;

    let _ = restores.delete(restore, &DeleteParams::default()).await;
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = configs.delete(cfg, &DeleteParams::default()).await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}

/// Wait until `<restore>-restore-creds-0` is gone from the projection namespace
/// and the reap is stamped on `status.cleanup.credsReapedAt`.
async fn wait_restore_creds_reaped(client: &kube::Client, restores: &Api<Restore>, restore: &str) {
    let secrets: Api<Secret> = Api::namespaced(client.clone(), PROJECTION_NS);
    let projected = format!("{restore}-restore-creds-0");
    wait_until(
        &format!("projected Secret {PROJECTION_NS}/{projected} to be reclaimed and stamped"),
        default_timeout(),
        poll_interval(),
        || async {
            if secrets.get_opt(&projected).await?.is_some() {
                return Ok(None);
            }
            let stamped = status_json(restores, restore)
                .await
                .get("cleanup")
                .and_then(|c| c.get("credsReapedAt"))
                .and_then(|v| v.as_str())
                .is_some();
            Ok(stamped.then_some(()))
        },
    )
    .await
    .unwrap_or_else(|e| {
        panic!(
            "the Restore's projected credential copy must be reclaimed once no mover Job of \
             it is left, and the reap stamped on status.cleanup.credsReapedAt: {e}"
        )
    });
}

/// Wait until claim `pvc` of populator `restore` reports `Populated`.
async fn wait_claim_populated(restores: &Api<Restore>, restore: &str, pvc: &str) {
    wait_until(
        &format!("{restore} claim {pvc} Populated"),
        default_timeout(),
        poll_interval(),
        || async {
            let status = status_json(restores, restore).await;
            let phase = status
                .get("claims")
                .and_then(|c| c.get(pvc))
                .and_then(|c| c.get("phase"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            Ok((phase.as_deref() == Some("Populated")).then_some(()))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("claim {pvc} of {restore} must reach Populated: {e}"));
}

/// **A populator Restore's copy is reclaimed between claims and projected again
/// for the next one (#812).**
///
/// The case the issue is about: a populator `Restore` kept as a PVC's
/// `dataSourceRef` is permanent by design, so a copy that lives as long as the
/// Restore lives forever. Two claims, one after the other:
///
/// * after claim A is `Populated`, the copy is gone and the reap is stamped;
/// * claim B then launches, which needs the copy back (the mover loads it with
///   `optional: false`), and is `Populated` too;
/// * the copy is gone AGAIN. This last step is what fails if the launch does not
///   clear the stamp: the second reap would be skipped as "already done" and
///   claim B's copy would stay.
///
/// CSI-conditional: a populator needs a provisioner that defers to
/// `dataSourceRef`.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + CSI + built images + helm install"]
async fn populator_projection_is_reaped_and_reprojected_for_a_later_claim() {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    use k8s_openapi::api::storage::v1::StorageClass;
    const CSI_STORAGE_CLASS: &str = "csi-hostpath-sc";

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace");
    let client = world.client().clone();
    let classes: Api<StorageClass> = Api::all(client.clone());
    if classes
        .get_opt(CSI_STORAGE_CLASS)
        .await
        .expect("read storageclasses")
        .is_none()
    {
        assert!(
            !std::env::var("KOPIUR_E2E_REQUIRE_CSI").is_ok_and(|v| v == "1"),
            "storageclass {CSI_STORAGE_CLASS} absent but KOPIUR_E2E_REQUIRE_CSI=1"
        );
        eprintln!("skipping: storageclass {CSI_STORAGE_CLASS} is not installed");
        return;
    }
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), PROJECTION_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), PROJECTION_NS);
    let restores: Api<Restore> = Api::namespaced(client.clone(), PROJECTION_NS);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-pop-crepo";
    let cfg = "e2e-proj-pop-cfg";
    let backup = "e2e-proj-pop-backup";
    let restore = "e2e-proj-pop";
    let claims = ["e2e-proj-pop-a", "e2e-proj-pop-b"];

    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-proj-pop")),
        )
        .await
        .expect("create S3 ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(PROJECTION_NS, cfg, crepo, true)),
        )
        .await
        .expect("create SnapshotPolicy with projection");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                PROJECTION_NS,
                backup,
                cfg,
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("seed Snapshot should Succeed");

    let mut populator = restore_json(PROJECTION_NS, restore, crepo, backup, true);
    populator["spec"]["target"] = serde_json::json!({ "populator": {} });
    restores
        .create(&PostParams::default(), &cr(populator))
        .await
        .expect("create populator Restore with projection");

    let claim = |name: &str| -> PersistentVolumeClaim {
        cr(serde_json::json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": { "name": name, "namespace": PROJECTION_NS },
            "spec": {
                "accessModes": ["ReadWriteOnce"],
                "storageClassName": CSI_STORAGE_CLASS,
                "resources": { "requests": { "storage": "1Gi" } },
                "dataSourceRef": {
                    "apiGroup": "kopiur.home-operations.com",
                    "kind": "Restore",
                    "name": restore,
                }
            }
        }))
    };

    for pvc in claims {
        pvcs.create(&PostParams::default(), &claim(pvc))
            .await
            .expect("create claiming PVC");
        // Populated means this claim's mover loaded the copy: for the second
        // claim, a copy projected afresh after the first one's was reclaimed.
        wait_claim_populated(&restores, restore, pvc).await;
        wait_restore_creds_reaped(&client, &restores, restore).await;
    }

    for pvc in claims {
        let _ = pvcs.delete(pvc, &DeleteParams::default()).await;
    }
    let _ = restores.delete(restore, &DeleteParams::default()).await;
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = configs.delete(cfg, &DeleteParams::default()).await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}
