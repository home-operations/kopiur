//! The CSI volume-populator prime PVC: creating it, rebinding its PV to the
//! claiming PVC, and finalizing the populate.

use super::*;

/// The selected-node annotation a late-binding (`WaitForFirstConsumer`) PVC carries
/// once the scheduler picks a node for its first consuming pod.
pub(super) const SELECTED_NODE_ANNOTATION: &str = "volume.kubernetes.io/selected-node";
/// Annotation kopiur stamps on a prime PV while it is temporarily forced to `Retain`
/// during the rebind — carries the PV's ORIGINAL reclaim policy so
/// [`finalize_populator`] can restore it once the consumer binds.
pub(super) const PRIME_ORIGINAL_RECLAIM_ANNOTATION: &str =
    "kopiur.home-operations.com/populator-original-reclaim-policy";

/// What to do with the `PersistentVolume` our populator earmarked, when tearing the
/// populate artifacts down. Closed so the two very different "the consumer is bound"
/// endings can never be confused — one of them reclaims the volume, the other must not.
pub(super) enum PrimePvAction<'a> {
    /// The consumer bound to OUR PV (the handover landed): restore the reclaim policy we
    /// stashed at rebind time and drop the annotation. The volume is now the consumer's.
    RestoreOriginalPolicy(&'a str),
    /// The handover was LOST (the consumer bound to a different PV). Our PV's `claimRef`
    /// points at a claim that is bound elsewhere, so the PV controller will mark it
    /// `Released` — and restoring the stashed policy (usually `Delete`) would then reap it,
    /// destroying the data we just restored. Force `Retain` and drop the annotation
    /// instead: the volume survives for the admin, and the stripped annotation makes the
    /// next pass see a plain already-bound claim (idempotent, no repeat Event).
    ForceRetain(&'a str),
    /// No PV of ours is involved (no rebind was ever issued).
    Leave,
}

/// True when `pvc.spec.dataSourceRef` claims the populator `Restore` named
/// `restore_name` (apiGroup `kopiur.home-operations.com`, kind `Restore`). Pure.
pub(super) fn pvc_claims_restore(
    pvc: &k8s_openapi::api::core::v1::PersistentVolumeClaim,
    restore_name: &str,
) -> bool {
    pvc.spec
        .as_ref()
        .and_then(|s| s.data_source_ref.as_ref())
        .is_some_and(|dsr| {
            dsr.kind == "Restore"
                && dsr.name == restore_name
                && dsr.api_group.as_deref() == Some("kopiur.home-operations.com")
        })
}

/// Whether the claim's `StorageClass` binds late (`WaitForFirstConsumer`), so the
/// prime PVC must wait for the scheduler to pick a node. A claim with no class named
/// is treated as `Immediate`.
pub(super) async fn consumer_storage_class_is_wffc(
    ctx: &Context,
    consumer: &k8s_openapi::api::core::v1::PersistentVolumeClaim,
) -> Result<bool> {
    use k8s_openapi::api::storage::v1::StorageClass;
    let Some(scn) = consumer
        .spec
        .as_ref()
        .and_then(|s| s.storage_class_name.clone())
    else {
        return Ok(false);
    };
    let sc_api: Api<StorageClass> = Api::all(ctx.client.clone());
    Ok(sc_api
        .get_opt(&scn)
        .await?
        .and_then(|sc| sc.volume_binding_mode)
        .as_deref()
        == Some("WaitForFirstConsumer"))
}

/// Create the prime PVC if absent: the claim's spec with the data source stripped (so
/// a provisioner gives it a fresh PV), pinned to `selected_node` for late binding, and
/// owned by the Restore. Idempotent.
pub(super) async fn ensure_prime_pvc(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    prime_name: &str,
    consumer: &k8s_openapi::api::core::v1::PersistentVolumeClaim,
    selected_node: Option<&str>,
) -> Result<()> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
    let site = io::RestoreSite::pinned(restore.status.as_ref());
    let restore_uid = restore.uid().unwrap_or_default();
    let namespace = site.namespace(namespace);
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    if let Some(existing) = pvc_api.get_opt(prime_name).await? {
        // `prime-<uid>` embeds the claim's own UID, so a claim of that name that
        // is not this restore's is not something to restore into.
        if site.is_foreign(&existing.metadata, &restore_uid) {
            return Err(Error::MissingDependency(io::name_conflict_message(
                "PersistentVolumeClaim",
                namespace,
                prime_name,
            )));
        }
        return Ok(());
    }
    let mut spec = consumer
        .spec
        .clone()
        .ok_or_else(|| Error::Invariant("claiming PVC has no spec".into()))?;
    // The prime PVC must be provisioned normally, NOT via the populator — strip the
    // data source and any bound-volume hints.
    spec.data_source = None;
    spec.data_source_ref = None;
    spec.volume_name = None;
    spec.selector = None;
    let mut annotations = std::collections::BTreeMap::new();
    if let Some(node) = selected_node {
        annotations.insert(SELECTED_NODE_ANNOTATION.to_string(), node.to_string());
    }
    let mut prime = PersistentVolumeClaim {
        metadata: ObjectMeta {
            name: Some(prime_name.to_string()),
            namespace: Some(namespace.to_string()),
            labels: Some(io::child_labels(&[(
                crate::consts::OP_LABEL,
                crate::consts::OP_RESTORE_POPULATE,
            )])),
            annotations: (!annotations.is_empty()).then_some(annotations),
            owner_references: Some(vec![io::owner_ref_for(restore, "Restore")?]),
            ..Default::default()
        },
        spec: Some(spec),
        status: None,
    };
    // In the operator namespace the Restore cannot own it: mark it instead.
    if let io::RestoreSite::Central { .. } = &site {
        io::mark_central_restore(
            &mut prime.metadata,
            &restore.namespace().unwrap_or_default(),
            &restore.name_any(),
            &restore_uid,
        );
    }
    match pvc_api
        .create(&kube::api::PostParams::default(), &prime)
        .await
    {
        Ok(_) => {
            tracing::info!(prime = %prime_name, %namespace, "created populator prime PVC");
            Ok(())
        }
        // Lost a create race with another reconcile — the PVC exists, which is all
        // this function guarantees in the Restore's own namespace. In the
        // operator namespace the winner must still be this restore's.
        Err(kube::Error::Api(e)) if e.code == 409 => match &site {
            io::RestoreSite::InNamespace => Ok(()),
            io::RestoreSite::Central { .. } => match pvc_api.get_opt(prime_name).await? {
                Some(winner) if site.is_foreign(&winner.metadata, &restore_uid) => {
                    Err(Error::MissingDependency(io::name_conflict_message(
                        "PersistentVolumeClaim",
                        namespace,
                        prime_name,
                    )))
                }
                Some(_) | None => Ok(()),
            },
        },
        Err(e) => Err(e.into()),
    }
}

/// Hand the prime PV to the claiming PVC: set it `Retain` (stashing the original
/// policy in an annotation), repoint `claimRef` at the consumer (clearing
/// `resourceVersion`), then delete the prime PVC. Returns `false` while the prime PV
/// isn't provisioned yet (caller requeues), `true` once the rebind is issued.
///
/// `scope` is where the prime PVC lives (the operator namespace for a central
/// restore); `namespace` is the claiming PVC's. A `PersistentVolume` is
/// cluster-scoped, so its `claimRef` can name a claim in either. A prime that
/// is not this restore's is never handed over: its volume holds someone else's
/// data.
pub(super) async fn rebind_prime_to_consumer(
    ctx: &Context,
    scope: &ArtifactScope,
    namespace: &str,
    prime_name: &str,
    consumer_name: &str,
    consumer_uid: &str,
) -> Result<bool> {
    use k8s_openapi::api::core::v1::{PersistentVolume, PersistentVolumeClaim};
    let pvc_api: Api<PersistentVolumeClaim> =
        Api::namespaced(ctx.client.clone(), scope.namespace());
    let pv_api: Api<PersistentVolume> = Api::all(ctx.client.clone());

    // Prime gone → rebind completed on a prior pass.
    let Some(prime) = pvc_api.get_opt(prime_name).await? else {
        return Ok(true);
    };
    if !scope.owns(&prime.metadata) {
        return Err(Error::MissingDependency(io::name_conflict_message(
            "PersistentVolumeClaim",
            scope.namespace(),
            prime_name,
        )));
    }
    // PV not provisioned/bound to the prime yet → requeue soon.
    let Some(pv_name) = prime
        .spec
        .as_ref()
        .and_then(|s| s.volume_name.clone())
        .filter(|v| !v.is_empty())
    else {
        return Ok(false);
    };
    let Some(pv) = pv_api.get_opt(&pv_name).await? else {
        return Ok(false);
    };

    let already = pv
        .spec
        .as_ref()
        .and_then(|s| s.claim_ref.as_ref())
        .is_some_and(|cr| {
            cr.name.as_deref() == Some(consumer_name) && cr.uid.as_deref() == Some(consumer_uid)
        });
    if !already {
        let original = pv
            .spec
            .as_ref()
            .and_then(|s| s.persistent_volume_reclaim_policy.clone())
            .unwrap_or_else(|| "Delete".to_string());
        let patch = serde_json::json!({
            "metadata": { "annotations": { PRIME_ORIGINAL_RECLAIM_ANNOTATION: original } },
            "spec": {
                "persistentVolumeReclaimPolicy": "Retain",
                "claimRef": {
                    "apiVersion": "v1",
                    "kind": "PersistentVolumeClaim",
                    "namespace": namespace,
                    "name": consumer_name,
                    "uid": consumer_uid,
                    // RFC 7386 merge: null removes the stale resourceVersion so the PV
                    // controller doesn't reject the rebind on a version mismatch.
                    "resourceVersion": null,
                },
            },
        });
        pv_api
            .patch(
                &pv_name,
                &kube::api::PatchParams::default(),
                &kube::api::Patch::Merge(patch),
            )
            .await?;
        tracing::info!(pv = %pv_name, consumer = %consumer_name, "populator: rebound prime PV to the claiming PVC");
    }
    // Safe now: the PV is Retain + claimRef→consumer, so deleting the prime PVC frees
    // the name without reaping the volume; the PV controller binds it to the consumer.
    if scope.is_central() {
        let _ = io::delete_exact(&pvc_api, &prime.metadata).await;
    } else {
        let _ = pvc_api
            .delete(prime_name, &kube::api::DeleteParams::default())
            .await;
    }
    Ok(true)
}

/// Tear the populate artifacts down: settle the earmarked PV per [`PrimePvAction`], then
/// GC the populate Job/ConfigMap and any leftover prime PVC. Every delete tolerates an
/// absent object, so this is safe to call on a partially-completed handshake.
///
/// In the operator namespace (a central restore) the Job and the prime are
/// deleted only when they carry this restore's UID label: their names derive
/// from a tenant-chosen Restore name, and other tenants' artifacts are there.
pub(super) async fn finalize_populator(
    ctx: &Context,
    scope: &ArtifactScope,
    populate_job: &str,
    prime_name: &str,
    pv: PrimePvAction<'_>,
) -> Result<()> {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::{ConfigMap, PersistentVolume, PersistentVolumeClaim};

    // Exhaustive: the two bound endings settle the PV very differently, and conflating them
    // would either leak a volume or destroy the restored data.
    let policy = match pv {
        PrimePvAction::RestoreOriginalPolicy(pv_name) => Some((pv_name, None)),
        PrimePvAction::ForceRetain(pv_name) => Some((pv_name, Some("Retain".to_string()))),
        PrimePvAction::Leave => None,
    };
    if let Some((pv_name, forced)) = policy {
        let pv_api: Api<PersistentVolume> = Api::all(ctx.client.clone());
        if let Some(pv) = pv_api.get_opt(pv_name).await? {
            // `forced` wins (a lost rebind keeps the volume); otherwise put back the policy
            // stashed at rebind time. With neither, the PV never went through our rebind —
            // leave it exactly as it is.
            let target = forced.or_else(|| {
                pv.metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(PRIME_ORIGINAL_RECLAIM_ANNOTATION))
                    .cloned()
            });
            if let Some(target) = target {
                let patch = serde_json::json!({
                    "metadata": { "annotations": { PRIME_ORIGINAL_RECLAIM_ANNOTATION: serde_json::Value::Null } },
                    "spec": { "persistentVolumeReclaimPolicy": target },
                });
                pv_api
                    .patch(
                        pv_name,
                        &kube::api::PatchParams::default(),
                        &kube::api::Patch::Merge(patch),
                    )
                    .await?;
            }
        }
    }
    let namespace = scope.namespace();
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    let cm_api: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), namespace);
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    let bg = kube::api::DeleteParams {
        propagation_policy: Some(kube::api::PropagationPolicy::Background),
        ..Default::default()
    };
    if scope.is_central() {
        // Ownership first, then the delete. No work-spec ConfigMap exists for a
        // central Job (that channel predates it), so none is deleted by name.
        if let Some(job) = job_api
            .get_opt(populate_job)
            .await?
            .filter(|job| scope.owns(&job.metadata))
        {
            let _ = io::delete_exact(&job_api, &job.metadata).await;
        }
        if let Some(prime) = pvc_api
            .get_opt(prime_name)
            .await?
            .filter(|prime| scope.owns(&prime.metadata))
        {
            let _ = io::delete_exact(&pvc_api, &prime.metadata).await;
        }
        return Ok(());
    }
    let _ = job_api.delete(populate_job, &bg).await;
    let _ = cm_api
        .delete(populate_job, &kube::api::DeleteParams::default())
        .await;
    let _ = pvc_api
        .delete(prime_name, &kube::api::DeleteParams::default())
        .await;
    Ok(())
}
