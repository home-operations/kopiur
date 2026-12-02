//! Source staging for `copyMethod: Snapshot`/`Clone`: capture a point-in-time
//! CSI snapshot (or clone) of the source PVC and run the mover against the
//! STAGE, not the live volume (ADR §3.3).

use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::Resource;
use kube::runtime::controller::Action;
use kube::runtime::events::{Event, EventType};

use kopiur_api::snapshot::SnapshotPhase;

use crate::consts::{FIX_SNAPSHOT_STACK_ACTION, SOURCE_STAGED_CONDITION, SOURCE_STAGED_REASON};
use crate::error::Result;
use crate::io;
use crate::jobs::VolumeMountSpec;

use super::{
    Admitted, Pass, StageScope, Step, backup_policy, cleanup_stage,
    snapshot_ready_status_with_condition, staged_conditions, with_stage_retry,
};

/// copyMethod: Snapshot/Clone — capture a point-in-time CSI snapshot (or clone) of
/// the source PVC and run the mover against the STAGE, not the live volume (ADR §3.3).
/// Done AFTER beforeSnapshot hooks so a quiesced app yields a consistent capture.
/// `Direct` (and any NFS source) returns NotApplicable and mounts the live source.
pub(super) async fn stage_source(
    pass: &Pass<'_>,
    admitted: &Admitted,
    owner: &OwnerReference,
    source_volume: &mut Option<VolumeMountSpec>,
) -> Result<Step<Option<String>>> {
    let (ctx, backup, _, namespace, name) = pass.parts();
    let (config, site) = (&admitted.recipe.config, &admitted.site);
    let outcome = io::resolve_staging(
        &ctx.client,
        &ctx.watch_scope,
        config,
        backup.spec.source.as_ref(),
        namespace,
        name,
        owner,
        site,
    )
    .await?;
    match outcome {
        io::StagingOutcome::NotApplicable => Ok(Step::Go(None)),
        io::StagingOutcome::Ready(staged) => stage_ready(pass, staged, source_volume)
            .await
            .map(|claim| Step::Go(Some(claim))),
        io::StagingOutcome::Waiting { reason, message } => {
            stage_waiting(pass, reason, message).await.map(Step::Stop)
        }
        io::StagingOutcome::Failed { reason, message } => {
            stage_failed(pass, admitted, reason, message)
                .await
                .map(Step::Stop)
        }
    }
}

/// The stage is ready: mount it, record it, and return the staged claim name.
async fn stage_ready(
    pass: &Pass<'_>,
    staged: io::StagedSource,
    source_volume: &mut Option<VolumeMountSpec>,
) -> Result<String> {
    let (_, backup, api, _, name) = pass.parts();
    // Mount the staged PVC in place of the live source — same mount path and
    // kopia source path, so the snapshot's recorded identity is unchanged.
    // `read_only` carries over deliberately: `readOnly: false` (#254) asks the
    // kubelet to apply fsGroup to whatever the mover mounts, and under a staged
    // copyMethod that IS the staged PVC. Dropping it here would silently disable
    // the flag for Snapshot/Clone — the very copyMethods where it is safe.
    if let Some(mount) = source_volume.as_mut() {
        *mount = VolumeMountSpec::pvc(
            staged.pvc_name.clone(),
            mount.mount_path.clone(),
            mount.read_only,
        );
    }
    // LIVE conditions base, not `backup`: staging runs LATE in the launch pass
    // and this patch REPLACES the array, so the reconcile-start copy would ERASE
    // the `CredentialsAvailable` clear and the #464 inherit heal written earlier in the pass,
    // resurrecting the very values they cleared — see `staged_conditions`.
    let conditions = staged_conditions(
        &io::live_conditions(api, name, backup).await,
        true,
        SOURCE_STAGED_REASON,
        &format!(
            "staged source ready ({}): pvc `{}`",
            staged.copy_method, staged.pvc_name
        ),
        backup.meta().generation,
    );
    io::patch_status(
        api,
        name,
        serde_json::json!({
            "conditions": conditions,
            "staged": {
                "copyMethod": staged.copy_method,
                "volumeSnapshotName": staged.volume_snapshot_name,
                // Present only under `groupBy: VolumeGroupSnapshot`.
                // The group has no ownerReferences, so recording it here
                // is how it stays observable and reapable.
                "volumeGroupSnapshotName": staged.volume_group_snapshot_name,
                "pvcName": staged.pvc_name,
                "ready": true,
                "storageClassName": staged.storage_class_name,
                "stagingTimeoutSeconds": staged.staging_timeout_seconds,
            },
        }),
    )
    .await?;
    Ok(staged.pvc_name)
}

/// The stage isn't usable yet — a normal, transient wait (`Ok`, never `Err`).
async fn stage_waiting(pass: &Pass<'_>, reason: &'static str, msg: String) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    // The stage isn't usable yet — a normal, transient wait. Two flavors,
    // named by the carried `reason`: the VolumeSnapshot becoming readyToUse
    // (`WaitingForVolumeSnapshot`) and the staged PVC binding on an
    // Immediate class (`WaitingForStagedPvcBind` — the CSI restore/clone is
    // provisioning). The message may carry the VolumeSnapshot's (possibly
    // transient) `status.error` as diagnostic context; that is NOT a
    // failure — see `StagingOutcome::Failed` for the deadline that is
    // (issue #198).
    // LIVE conditions base — same reason as `stage_ready`, and it matters
    // MORE here: this arm returns early, so the run does not reach the
    // Job-creation patch that would otherwise re-fold a clobbered heal.
    let conditions = staged_conditions(
        &io::live_conditions(api, name, backup).await,
        false,
        reason,
        &msg,
        backup.meta().generation,
    );
    // if_changed: the wait message is deterministic per VolumeSnapshot
    // (fixed deadline), so steady-state reconciles don't churn status.
    let current = serde_json::to_value(&backup.status).ok();
    let changed = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?;
    // An expected wait inside the staging deadline is NOT an error (#695):
    // it used to return `Err(MissingDependency)`, so every poll published
    // a `Warning` "missing dependency" Event for a VolumeSnapshot that was
    // merely still being cut, and doctor's recent-warnings check flagged
    // healthy runs. Announce it once as a `Normal` Event (on the condition
    // transition; the message is deterministic per VolumeSnapshot), poll
    // on the same cadence the error path used, and leave `Warning` to the
    // deadline: `StagingOutcome::Failed` (`stage_failed`).
    if changed {
        // The pure `staging_wait_event` pins the shape; the shared
        // best-effort primitive publishes it.
        let Event {
            type_,
            reason,
            action,
            note,
            ..
        } = staging_wait_event(reason, &msg);
        io::publish_event(
            &ctx.recorder,
            &io::event_ref(backup),
            type_,
            &reason,
            &action,
            note.unwrap_or_default(),
        )
        .await;
    }
    Ok(Action::requeue(staging_wait_requeue(namespace, name)))
}

/// Staging cannot produce the stage: TERMINAL `Failed`.
async fn stage_failed(
    pass: &Pass<'_>,
    admitted: &Admitted,
    reason: &'static str,
    message: String,
) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let (config, site) = (&admitted.recipe.config, &admitted.site);
    let pinned_stage = pass.stage();
    // Staging cannot produce the stage (stack/class missing, source not
    // CSI, or the VolumeSnapshot missed the staging deadline). TERMINAL:
    // this write stamps `Failed` + `Stalled=True`, and the one-shot
    // discipline (`run_decision` → `TerminalFailed` → `await_change`)
    // never re-enters staging — a NEW Snapshot (e.g. the next scheduled
    // run) is how a retry happens. Mirrors the preflight-expired path:
    // patch + specific Warning Event + completed(failed) metric +
    // `Ok(await_change)` — deliberately NOT an `Error::Validation`, whose
    // generic `InvalidSpec` event would tell the user to fix a spec that
    // isn't broken.
    let mut status = snapshot_ready_status_with_condition(
        backup,
        SnapshotPhase::Failed,
        reason,
        &message,
        SOURCE_STAGED_CONDITION,
        false,
    );
    // Stamp the staged block (deterministic names, `ready: false`) even on
    // failure: every cleanup site is gated on `status.staged.is_some()`,
    // and without this stamp a staging-phase failure left an
    // already-created VolumeSnapshot (applied BEFORE the readyToUse
    // deadline is evaluated) holding a backend snapshot until CR deletion.
    let staging_timeout_seconds = kopiur_api::resolve_timeout(
        config
            .spec
            .staging
            .as_ref()
            .and_then(|s| s.timeout.as_deref()),
        crate::consts::DEFAULT_STAGING_TIMEOUT,
    )
    .map(|d| d.as_secs() as i64)
    .unwrap_or(0);
    status["staged"] = serde_json::json!({
        "copyMethod": format!("{:?}", config.spec.copy_method),
        // Clone never creates a VolumeSnapshot — don't record a name that
        // could never exist.
        "volumeSnapshotName": (config.spec.copy_method != kopiur_api::CopyMethod::Clone)
            .then(|| io::volume_snapshot_name(name)),
        "pvcName": site.staged_pvc_name(name),
        "ready": false,
        "stagingTimeoutSeconds": staging_timeout_seconds,
    });
    let current = serde_json::to_value(&backup.status).ok();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), status).await?;
    if wrote {
        io::publish_warning_event(ctx, backup, reason, FIX_SNAPSHOT_STACK_ACTION, &message).await;
        tracing::warn!(backup = %name, reason, "source staging failed: {message}");
        // This write is the real Failed transition (guarded by `wrote`);
        // TerminalFailed won't re-count it.
        ctx.metrics
            .inc_snapshot_completed("failed", namespace, backup_policy(backup));
    }
    // Reap whatever staging already created, NOW (idempotent, 404-tolerant,
    // PVC-before-VS — the snapshot-controller's as-source-protection
    // finalizer drains an in-flight restore safely). The stamped `staged`
    // block also lets the terminal-path gates re-issue this on any later
    // reconcile, covering a crash between the patch above and this call.
    // No mover Job exists yet, so nothing can start a pod on the claim.
    // UNGATED on purpose: `backup` is the pre-patch object, so
    // `has_stage` may say no even though staging objects exist.
    let launch_stage = StageScope {
        site,
        ..pinned_stage
    };
    let stage = cleanup_stage(&launch_stage, io::DetachGate::Enforce).await?;
    Ok(with_stage_retry(Action::await_change(), stage))
}

/// **Pure.** The Event an in-deadline staging wait publishes: `Normal`,
/// reason = the wait's own condition reason (`WaitingForVolumeSnapshot`,
/// `WaitingForStagedPvcBind`, `WaitingForVolumeGroupSnapshot`). A wait the
/// controller expects to end on its own is a milestone, not a problem; only
/// missing the staging deadline is (`StagingOutcome::Failed` publishes the
/// `Warning`). See #695.
pub(crate) fn staging_wait_event(reason: &str, message: &str) -> Event {
    io::build_event(
        EventType::Normal,
        reason,
        "WaitForStage",
        message.to_string(),
    )
}

/// **Pure.** How soon an in-deadline staging wait polls again: the same
/// per-object-jittered transient cadence the old `Err(MissingDependency)` path
/// requeued on, so moving the wait off the error path changed what it SAYS,
/// not how fast it notices the stage became ready.
pub(crate) fn staging_wait_requeue(namespace: &str, name: &str) -> Duration {
    crate::error::jittered_transient_requeue("Snapshot", Some(namespace), name)
}
