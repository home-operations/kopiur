//! The direct restore's target PVC: ensuring it, and the PVC-handover delivery
//! (a target PVC that becomes a populator claim).

use super::*;

/// **Pure.** Whether the claiming PVC `consumer` is the one this restore's
/// `target.pvc` names, i.e. a claim the operator authored. Exhaustive over
/// [`RestoreTarget`].
pub(super) fn is_handover_claim(target: &RestoreTarget, consumer: &str) -> bool {
    match target {
        RestoreTarget::Pvc(template) => template.name == consumer,
        RestoreTarget::PvcRef(_) | RestoreTarget::Populator(_) | RestoreTarget::StreamExec(_) => {
            false
        }
    }
}

/// Create the `target.pvc` PVC if it doesn't exist (idempotent). Deliberately
/// NOT owner-referenced to the `Restore`: the restored data must survive
/// `kubectl delete restore` — GC'ing the target PVC with the CR would destroy
/// what the user just recovered. Missing `capacity` is rejected (webhook + here,
/// defensively): a silently-defaulted size could truncate the restored data.
///
/// `claims` is `Some(restore name)` for a handover ([`PvcDelivery::Handover`]):
/// the PVC is then created as a claim on that `Restore`.
pub(super) async fn ensure_restore_target_pvc(
    ctx: &Context,
    namespace: &str,
    template: &kopiur_api::restore::PvcTemplate,
    claims: Option<&str>,
) -> Result<()> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    if pvc_api.get_opt(&template.name).await?.is_some() {
        return Ok(());
    }
    let pvc = build_restore_target_pvc(namespace, template, claims)?;
    match pvc_api
        .create(&kube::api::PostParams::default(), &pvc)
        .await
    {
        Ok(_) => {
            tracing::info!(pvc = %template.name, %namespace, handover = claims.is_some(), "created restore target PVC");
            Ok(())
        }
        // Lost a create race with another reconcile — the PVC exists, which is
        // all this function guarantees.
        Err(kube::Error::Api(e)) if e.code == 409 => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// **Pure.** The PVC a `target.pvc` restore creates.
///
/// With `claims: Some(restore)` its `dataSourceRef` names that `Restore`. No
/// provisioner fills such a claim: it stays unbound until the populator
/// handshake binds the restored volume to it. The reference is immutable, so
/// the PVC records for good which way it was filled.
pub(super) fn build_restore_target_pvc(
    namespace: &str,
    template: &kopiur_api::restore::PvcTemplate,
    claims: Option<&str>,
) -> Result<k8s_openapi::api::core::v1::PersistentVolumeClaim> {
    let capacity = template.capacity.as_deref().ok_or_else(|| {
        Error::Validation(format!(
            "restore target.pvc {:?} has no capacity. Fix: set target.pvc.capacity (e.g. \
             10Gi, at least the size of the restored data)",
            template.name
        ))
    })?;
    // `Unknown` (legacy stored) modes never reach here: `validate_restore` runs at
    // reconcile entry and rejects them per-CR with the value quoted.
    let access_modes: Vec<String> = if template.access_modes.is_empty() {
        vec!["ReadWriteOnce".to_string()]
    } else {
        template
            .access_modes
            .iter()
            .map(|m| m.mode_str().to_string())
            .collect()
    };
    let mut pvc: k8s_openapi::api::core::v1::PersistentVolumeClaim = serde_json::from_value(
        serde_json::json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": {
                "name": template.name,
                "namespace": namespace,
                "labels": io::child_labels(&[(crate::consts::OP_LABEL, crate::consts::OP_RESTORE_TARGET)]),
            },
            "spec": {
                "accessModes": access_modes,
                "resources": { "requests": { "storage": capacity } },
                "storageClassName": template.storage_class_name,
            },
        }),
    )?;
    if let (Some(restore), Some(spec)) = (claims, pvc.spec.as_mut()) {
        spec.data_source_ref = Some(k8s_openapi::api::core::v1::TypedObjectReference {
            api_group: Some(kopiur_api::GROUP.to_string()),
            kind: "Restore".to_string(),
            name: restore.to_string(),
            namespace: None,
        });
    }
    Ok(pvc)
}

/// Decide how this restore delivers data to a `target.pvc` PVC (see
/// [`pvc_delivery`]). Every other target answers [`PvcDelivery::Mount`]
/// without a read: the question is not asked of them.
///
/// The answer depends only on the PVC and on what this restore recorded in its
/// own status, never on the repository's current `execution`: it must be the
/// same on every reconcile.
pub(super) async fn target_pvc_delivery(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    name: &str,
) -> Result<PvcDelivery> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let template = match &restore.spec.target {
        RestoreTarget::Pvc(template) => template,
        RestoreTarget::PvcRef(_) | RestoreTarget::Populator(_) | RestoreTarget::StreamExec(_) => {
            return Ok(PvcDelivery::Mount);
        }
    };
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    let target = match pvc_api.get_opt(&template.name).await? {
        None => TargetPvcState::Absent,
        Some(pvc) if pvc_claims_restore(&pvc, name) => TargetPvcState::ClaimsRestore,
        Some(_) => TargetPvcState::Plain,
    };
    Ok(pvc_delivery(
        target,
        handover_started(restore.status.as_ref()),
    ))
}

/// Give the claim of a `target.pvc` handover the source the direct pass pinned.
///
/// The direct pipeline resolves the source and pins it in the top-level
/// `status.resolved` BEFORE it creates the claim. The populator pipeline pins
/// per claim, in `status.claims.<pvc>`, and reads nothing else. Without this
/// step the claim would resolve a second time, and could pick a newer snapshot
/// than the one already pinned, or find none where one was found (ADR §4.6: a
/// restore never retargets).
///
/// The pin, and the open `waitTimeout` window, are copied into the claim's
/// record once, bound to the UID of the claim PVC. A replacement claim has
/// another UID, so its record is stale and it resolves afresh: the copied pin
/// is never a fallback for a later claim. A crash between creating the PVC and
/// writing the record is harmless, because this runs on every pass until the
/// record exists.
///
/// Returns the `Restore` the rest of the pass must use when the record is not
/// in the cached copy: the live object, with the record in it.
pub(super) async fn carry_handover_pin(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
    template: &kopiur_api::restore::PvcTemplate,
) -> Result<Option<Box<Restore>>> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let has_record = |r: &Restore| {
        r.status
            .as_ref()
            .is_some_and(|s| s.claims.contains_key(&template.name))
    };
    if has_record(restore) {
        return Ok(None);
    }
    let Some(mut live) = api.get_opt(name).await? else {
        return Ok(None);
    };
    if has_record(&live) {
        return Ok(Some(Box::new(live)));
    }
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    let claim_uid = pvc_api
        .get_opt(&template.name)
        .await?
        .filter(|pvc| pvc_claims_restore(pvc, name))
        .and_then(|pvc| pvc.metadata.uid);
    let Some(record) = handover_claim_seed(live.status.as_ref(), claim_uid) else {
        return Ok(None);
    };
    io::patch_status(
        api,
        name,
        serde_json::json!({ "claims": { template.name.clone(): record } }),
    )
    .await?;
    live.status
        .get_or_insert_with(Default::default)
        .claims
        .insert(template.name.clone(), record);
    Ok(Some(Box::new(live)))
}

/// **Pure.** The first record of a handover claim: the direct pass's pin and
/// its wait anchor, bound to the claim PVC's UID. `None` when there is nothing
/// to carry (the direct pass pinned nothing, as for a selection the mover
/// resolves in-Job) or no claim to bind it to.
pub(super) fn handover_claim_seed(
    status: Option<&kopiur_api::RestoreStatus>,
    claim_uid: Option<String>,
) -> Option<kopiur_api::RestoreClaimStatus> {
    let status = status?;
    let resolved = status.resolved.clone()?;
    Some(kopiur_api::RestoreClaimStatus {
        uid: Some(claim_uid?),
        source_path: resolved
            .identity
            .as_ref()
            .and_then(|i| i.source_path.clone()),
        resolved: Some(resolved),
        wait_started_at: status.wait_started_at.clone(),
        ..Default::default()
    })
}

/// **Pure.** Whether this restore already hands a volume over: it is pinned to
/// the operator namespace, or it tracks a claim.
pub(super) fn handover_started(status: Option<&kopiur_api::RestoreStatus>) -> bool {
    matches!(
        io::RestoreSite::pinned(status),
        io::RestoreSite::Central { .. }
    ) || status.is_some_and(|s| !s.claims.is_empty())
}

/// Whether the PVC a direct `target.pvc` restore is about to create should be
/// a claim on the Restore (see [`creates_claim`]). `false` whenever a PVC of
/// that name already exists: the restore then writes into it in place.
pub(super) async fn target_pvc_becomes_claim(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    template: &kopiur_api::restore::PvcTemplate,
    has_snapshot: bool,
) -> Result<bool> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let started_direct = direct_restore_started(restore.status.as_ref());
    // The repository and the PVC are only read when their answer can decide.
    if !has_snapshot || started_direct {
        return Ok(false);
    }
    let central = restore_repository_is_central(ctx, restore, namespace).await?;
    if !creates_claim(has_snapshot, started_direct, central) {
        return Ok(false);
    }
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    Ok(pvc_api.get_opt(&template.name).await?.is_none())
}

/// **Pure.** Whether this restore already ran, or is running, as a direct
/// restore: it left `Pending`/`Resolving` and tracks no claim. Exhaustive over
/// [`RestorePhase`].
pub(super) fn direct_restore_started(status: Option<&kopiur_api::RestoreStatus>) -> bool {
    let Some(status) = status else {
        return false;
    };
    status.claims.is_empty()
        && match status.phase.as_ref() {
            None | Some(RestorePhase::Pending | RestorePhase::Resolving) => false,
            Some(
                RestorePhase::Restoring
                | RestorePhase::Completed
                | RestorePhase::Failed
                | RestorePhase::Unknown(_),
            ) => true,
        }
}
