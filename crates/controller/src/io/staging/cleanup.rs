//! Reaping a backup's staged objects once its mover is done: mover pods, the
//! detach wait (#784), the `Retain`-PV reclaim (#82), the staged PVC and the
//! `VolumeSnapshot`.

use k8s_openapi::api::core::v1::{PersistentVolume, PersistentVolumeClaim, Pod};
use kube::Api;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};

use super::{cleanup_plan, volume_snapshot_api, volume_snapshot_name};
use crate::error::{Error, Result};
use crate::io::apply::{FIELD_MANAGER, delete_if_present};
use crate::io::central::{MoverSite, StageCleanup};
use crate::io::detach::{DetachGate, DetachWait};

/// Reap the staged objects a backup created (idempotent; 404-tolerant). Deletes the
/// finished mover **pod** first (a completed Job pod still references the staged PVC via
/// `spec.volumes`, so `kubernetes.io/pvc-protection` blocks the PVC's deletion until the
/// pod is gone — but the Job object is left intact so the reconcile's terminal-state
/// detection still sees a completed Job and does NOT re-run the backup). Then waits
/// until no `VolumeAttachment` names the staged PV
/// ([`crate::io::detach::claim_detach_gate`], #784), patches a bound staged PV `Retain → Delete` (so a `Retain` StorageClass doesn't leak the PV +
/// backend volume), and deletes the staged PVC and the VolumeSnapshot. Safe to call on
/// every terminal reconcile — once the objects are gone it is a no-op.
///
/// `detach` says whether the wait may run. Pass [`DetachGate::Enforce`] only when the
/// mover Job is finished or gone: a live Job replaces the pod deleted here, and the
/// replacement attaches the volume again.
///
/// `site` locates the staged PVC and the mover pods. Under central execution they
/// are in the operator namespace and carry no owner reference, so a claim is
/// deleted only when its label names `snapshot_uid`; the `ReferenceGrant` beside
/// the `VolumeSnapshot` is deleted with it. A claim that belongs to another run
/// ([`MoverSite::is_foreign`]) is never touched, on either site.
///
/// Returns [`StageCleanup::Retry`] while the staged volume is still attached
/// (nothing after the pod delete has run yet), and for a central run whose
/// deleted `VolumeSnapshot` is still held by the CSI provisioner's finalizer
/// (see [`crate::io::central::release_source_protection`]). Both waits are bounded.
pub async fn cleanup_staged_source(
    client: &kube::Client,
    ns: &str,
    snapshot_cr: &str,
    group: Option<&kopiur_api::SnapshotSourceGroup>,
    site: &MoverSite,
    snapshot_uid: &str,
    detach: DetachGate,
) -> Result<StageCleanup> {
    let staged_pvc = site.staged_pvc_name(snapshot_cr);
    let stage_ns = site.namespace(ns);
    let vs_name = volume_snapshot_name(snapshot_cr);
    // The pods to release are the mover Job's. In-namespace this keeps the
    // historical selector (the raw Snapshot name).
    let job_label = match site {
        MoverSite::InNamespace => snapshot_cr.to_string(),
        MoverSite::Central(central) => central.job_name.clone(),
    };

    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), stage_ns);
    let staged = pvc_api
        .get_opt(&staged_pvc)
        .await?
        .filter(|pvc| !site.is_foreign(&pvc.metadata, snapshot_uid));
    if let Some(pvc) = staged {
        // The claim is about to go, and with it the only proof that the restore
        // from the VolumeSnapshot finished. Record it first (central runs only:
        // see `central::source_protection_decision`).
        // The snapshot is read off the claim: a group member restores from a
        // member snapshot, whose name only the claim records.
        if let MoverSite::Central(_) = site
            && let Some(restored_from) = crate::io::central::staged_from_snapshot(&pvc, ns)
            && crate::io::central::stage_restore_finished(&pvc, ns, &restored_from)
        {
            crate::io::central::mark_stage_restored(client, ns, &restored_from).await;
        }
        // Release pvc-protection: delete the finished mover pod(s) (the backup Job is
        // named after the Snapshot CR). The Job object itself is preserved. Use
        // list + delete-by-name (not delete_collection), since the controller is granted
        // the `delete`/`list` verbs but NOT the distinct `deletecollection` verb.
        delete_mover_pods(client, stage_ns, &job_label).await?;
        // The pod is going, but its volume is detached only afterwards. A PV
        // released before that makes the CSI provisioner log `VolumeFailedDelete`
        // until the detach finishes (#784), so come back instead. Nothing below
        // may run first: the reclaim patch and the VolumeSnapshot delete both
        // act on a volume that is still in use.
        if claim_waits_for_detach(client, &pvc_api, &pvc, detach).await {
            return Ok(StageCleanup::Retry);
        }
        reclaim_bound_pv(client, &pvc).await?;
        delete_if_present(&pvc_api, &staged_pvc, &DeleteParams::background()).await?;
    }

    // Under `groupBy: VolumeGroupSnapshot` the capture is SHARED, so this
    // member owns no `<cr>-snap` of its own and must not delete the member
    // snapshot directly — the group cascades onto it, and deleting it here
    // would race the as-source-protection ordering the block above exists for.
    // Instead try to reap the group itself; that is a no-op unless every
    // sibling is done, and fails closed if the sibling list cannot be read.
    if let Some(group) = group {
        let reaped = crate::io::group_staging::cleanup_group_if_unused(
            client,
            &group.namespace,
            &group.volume_group_snapshot_name,
        )
        .await?;
        return match site {
            MoverSite::InNamespace => Ok(StageCleanup::Complete),
            MoverSite::Central(_) => {
                delete_if_present(
                    &crate::io::central::reference_grant_api(client, ns),
                    &crate::io::central::reference_grant_name(snapshot_cr),
                    &DeleteParams::background(),
                )
                .await?;
                Ok(crate::io::group_staging::release_group_source_protection(
                    client,
                    &group.namespace,
                    &group.volume_group_snapshot_name,
                    reaped,
                )
                .await)
            }
        };
    }

    let vs_api = volume_snapshot_api(client, ns);
    if vs_api.get_opt(&vs_name).await?.is_some() {
        delete_if_present(&vs_api, &vs_name, &DeleteParams::background()).await?;
    }
    match site {
        MoverSite::InNamespace => Ok(StageCleanup::Complete),
        MoverSite::Central(_) => {
            // 404-tolerant on both counts: already gone, or the kind is not served.
            delete_if_present(
                &crate::io::central::reference_grant_api(client, ns),
                &crate::io::central::reference_grant_name(snapshot_cr),
                &DeleteParams::background(),
            )
            .await?;
            Ok(crate::io::central::release_source_protection(client, ns, &vs_name).await)
        }
    }
}

/// Delete the pods of the mover Job `job_label` in `namespace`. List + delete
/// by name (not `delete_collection`): the controller is granted `delete` and
/// `list` on pods, but not the distinct `deletecollection` verb.
async fn delete_mover_pods(client: &kube::Client, namespace: &str, job_label: &str) -> Result<()> {
    let pod_api: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let mover_pods = pod_api
        .list(&ListParams::default().labels(&format!("batch.kubernetes.io/job-name={job_label}")))
        .await?
        .items;
    for pod in mover_pods {
        if let Some(pod_name) = pod.metadata.name {
            delete_if_present(&pod_api, &pod_name, &DeleteParams::background()).await?;
        }
    }
    Ok(())
}

/// Whether the deletion of the staged claim `pvc` has to wait for its volume to
/// detach ([`crate::io::detach::claim_detach_gate`]). Never under
/// [`DetachGate::Skip`]. Exhaustive (no `_ =>`).
async fn claim_waits_for_detach(
    client: &kube::Client,
    pvc_api: &Api<PersistentVolumeClaim>,
    pvc: &PersistentVolumeClaim,
    detach: DetachGate,
) -> bool {
    match detach {
        DetachGate::Skip => false,
        DetachGate::Enforce => {
            let now = chrono::Utc::now().timestamp();
            match crate::io::detach::claim_detach_gate(client, pvc_api, pvc, now).await {
                DetachWait::Wait => true,
                DetachWait::DeleteNow | DetachWait::TimedOut { .. } => false,
            }
        }
    }
}

/// Patch the PV a staged claim is bound to `Retain → Delete`, so the underlying
/// volume is reclaimed even on a `Retain` StorageClass (the #82 OpenEBS-ZFS
/// leak). A no-op for an unbound claim ([`cleanup_plan`]) and for a PV that is
/// gone.
async fn reclaim_bound_pv(client: &kube::Client, pvc: &PersistentVolumeClaim) -> Result<()> {
    let Some(pv_name) = cleanup_plan(pvc).reclaim_pv else {
        return Ok(());
    };
    let pv_api: Api<PersistentVolume> = Api::all(client.clone());
    let patch = serde_json::json!({ "spec": { "persistentVolumeReclaimPolicy": "Delete" } });
    match pv_api
        .patch(
            &pv_name,
            &PatchParams::apply(FIELD_MANAGER),
            &Patch::Merge(&patch),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
        Err(e) => Err(Error::Kube(e)),
    }
}
