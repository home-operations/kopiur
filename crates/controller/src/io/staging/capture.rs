//! The capture half of staging: a member of a shared `VolumeGroupSnapshot`, or
//! this run's own `VolumeSnapshot` (class pick + `readyToUse` wait).

use kopiur_api::SnapshotPolicy;

use super::{
    ClassDecision, REASON_NO_CLASS, REASON_SOURCE_NOT_CSI, REASON_STACK_MISSING, StageContext,
    StagedFill, StagingOutcome, VsWait, build_volume_snapshot, data_source_for, decide_class,
    explicit_class_not_found_message, list_snapshot_classes, no_class_for_driver_message,
    read_volume_snapshot, source_not_csi_message, source_unbound_message, stack_missing_message,
    volume_snapshot_api, vs_wait_outcome,
};
use crate::error::Result;
use crate::io::apply::apply;

/// The `groupBy: VolumeGroupSnapshot` capture: converge on the shared group and
/// restore this member's private staged PVC from its OWN member snapshot.
pub(super) async fn stage_group_member(
    stage: &StageContext<'_>,
    policy: &SnapshotPolicy,
    group: &kopiur_api::SnapshotSourceGroup,
    source_index: usize,
    pvc: &kopiur_api::PvcTargetRef,
    provisioner: Option<&str>,
) -> Result<StagingOutcome> {
    match crate::io::group_staging::resolve_group_stage(
        stage.client,
        policy,
        group,
        source_index,
        &pvc.namespace,
        &pvc.name,
        provisioner,
        stage.timeout,
    )
    .await?
    {
        crate::io::group_staging::GroupStage::Ready { member } => {
            stage
                .stage_pvc(
                    StagedFill {
                        data_source: data_source_for(
                            policy.spec.copy_method,
                            stage.source_name,
                            &member.volume_snapshot_name,
                        ),
                        restore_size: member.restore_size.as_ref().map(|q| q.0.as_str()),
                        // Each member restores from its OWN member snapshot, so a
                        // central member is granted that one snapshot.
                        from: crate::io::central::CrossNamespaceSource::VolumeSnapshot(
                            &member.volume_snapshot_name,
                        ),
                    },
                    Some(member.volume_snapshot_name.clone()),
                    Some(group.volume_group_snapshot_name.clone()),
                    "Snapshot",
                )
                .await
        }
        crate::io::group_staging::GroupStage::Waiting { reason, message } => {
            Ok(StagingOutcome::Waiting { reason, message })
        }
        crate::io::group_staging::GroupStage::Failed { reason, message } => {
            Ok(StagingOutcome::Failed { reason, message })
        }
    }
}

/// The `copyMethod: Snapshot` capture: pick a VolumeSnapshotClass for the
/// source's driver, cut (SSA, idempotent) the VolumeSnapshot, wait for
/// `readyToUse`, then restore the staged PVC from it.
pub(super) async fn stage_from_volume_snapshot(
    stage: &StageContext<'_>,
    policy: &SnapshotPolicy,
    provisioner: Option<String>,
    source_bound: bool,
    vs_name: &str,
) -> Result<StagingOutcome> {
    let (client, ns, source_name) = (stage.client, stage.ns, stage.source_name);
    // Provisioner (CSI driver) of the source — required to match a class.
    let Some(provisioner) = provisioner else {
        let message = if source_bound {
            source_not_csi_message(ns, source_name)
        } else {
            source_unbound_message(ns, source_name)
        };
        return Ok(StagingOutcome::Failed {
            reason: REASON_SOURCE_NOT_CSI,
            message,
        });
    };
    let class = match pick_snapshot_class(client, policy, &provisioner).await? {
        Ok(class) => class,
        Err(outcome) => return Ok(outcome),
    };

    // Create (SSA, idempotent) the VolumeSnapshot and wait for readyToUse.
    let vs = build_volume_snapshot(vs_name, ns, source_name, Some(&class), stage.owner.clone());
    apply(&volume_snapshot_api(client, ns), vs_name, &vs).await?;

    let restore_size =
        match await_volume_snapshot(client, ns, vs_name, &class, stage.timeout).await? {
            Ok(restore_size) => restore_size,
            Err(outcome) => return Ok(outcome),
        };
    stage
        .stage_pvc(
            StagedFill {
                data_source: data_source_for(policy.spec.copy_method, source_name, vs_name),
                restore_size: restore_size.as_deref(),
                from: crate::io::central::CrossNamespaceSource::VolumeSnapshot(vs_name),
            },
            Some(vs_name.to_string()),
            None,
            "Snapshot",
        )
        .await
}

/// Preflight the snapshot stack and pick the VolumeSnapshotClass for
/// `provisioner`: `Ok(Ok(class))`, or `Ok(Err(outcome))` with the failure to
/// surface (no stack, or no single matching class).
async fn pick_snapshot_class(
    client: &kube::Client,
    policy: &SnapshotPolicy,
    provisioner: &str,
) -> Result<std::result::Result<String, StagingOutcome>> {
    let Some(classes) = list_snapshot_classes(client).await? else {
        return Ok(Err(StagingOutcome::Failed {
            reason: REASON_STACK_MISSING,
            message: stack_missing_message(provisioner),
        }));
    };
    let failed = |message| {
        Ok(Err(StagingOutcome::Failed {
            reason: REASON_NO_CLASS,
            message,
        }))
    };
    match decide_class(
        &classes,
        provisioner,
        policy.spec.volume_snapshot_class_name.as_deref(),
    ) {
        ClassDecision::Use(name) => Ok(Ok(name)),
        ClassDecision::ExplicitNotFound(name) => {
            failed(explicit_class_not_found_message(&name, provisioner))
        }
        ClassDecision::NoneForDriver(driver) => failed(no_class_for_driver_message(&driver)),
        ClassDecision::Ambiguous { driver, candidates } => failed(format!(
            "multiple VolumeSnapshotClasses match driver `{driver}` ({}) and none is \
             the default. Fix: set volumeSnapshotClassName",
            candidates.join(", ")
        )),
    }
}

/// Wait for the VolumeSnapshot to become `readyToUse`, bounded by the staging
/// deadline (issue #198): a `status.error` alone is never fatal —
/// external-snapshotter sets it during benign retry loops — only the deadline
/// fails staging. `Ok(Ok(restore_size))` once ready, else `Ok(Err(outcome))`
/// with the Waiting/Failed outcome to surface.
async fn await_volume_snapshot(
    client: &kube::Client,
    ns: &str,
    vs_name: &str,
    class: &str,
    timeout: Option<std::time::Duration>,
) -> Result<std::result::Result<Option<String>, StagingOutcome>> {
    let Some(obs) = read_volume_snapshot(client, ns, vs_name).await? else {
        // Not visible yet (SSA create still propagating) → requeue.
        return Ok(Err(StagingOutcome::Waiting {
            reason: crate::consts::STAGING_WAITING_REASON,
            message: format!("waiting for VolumeSnapshot `{ns}/{vs_name}` to become readyToUse"),
        }));
    };
    Ok(
        match vs_wait_outcome(&obs, ns, vs_name, class, timeout, chrono::Utc::now()) {
            VsWait::Ready { restore_size } => Ok(restore_size),
            VsWait::Waiting(message) => Err(StagingOutcome::Waiting {
                reason: crate::consts::STAGING_WAITING_REASON,
                message,
            }),
            VsWait::Failed { reason, message } => Err(StagingOutcome::Failed { reason, message }),
        },
    )
}
