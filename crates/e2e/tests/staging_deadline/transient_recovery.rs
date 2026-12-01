//! A transient VolumeSnapshot error recovers and does not fail the backup.

use super::*;

/// RECOVER (#198): a transient VolumeSnapshot `status.error` must be observed as a
/// WAIT (phase stays `Pending`), and staging must recover once the VS is ready.
/// Pre-fix code terminally Failed the Snapshot on first sight of the error — this
/// test times out at the `WaitingForVolumeSnapshot` wait on that code.
#[tokio::test]
#[ignore = "requires the e2e harness + the CSI snapshot stack (mise run //crates/e2e:test)"]
async fn transient_volumesnapshot_error_recovers_and_does_not_fail_the_backup() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    require_snapshot_stack(&client).await;

    let prefix = "e2e-sd-recover";
    // Quiesce the snapshot-controller BEFORE any CR exists: the operator's
    // VolumeSnapshot must be born into a world where only the test writes VS status
    // (a live controller could make it genuinely ready before the injection).
    scale_snapshot_controller(&client, 0)
        .await
        .expect("scale down snapshot-controller");
    let result = async {
        setup_scenario(&client, prefix, "staging-recover", serde_json::json!({})).await?;
        recover_body(&client, prefix).await
    }
    .await;
    // Restore the controller on ALL exit paths before propagating the verdict, so a
    // failure here can't break the snapshot stack for later tests.
    let restored = scale_snapshot_controller(&client, 1).await;
    teardown_scenario(&client, prefix).await;
    restored.expect("restore snapshot-controller");
    result.expect("transient-error recovery scenario");
}

async fn recover_body(client: &kube::Client, prefix: &str) -> anyhow::Result<()> {
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let vs_api = volume_snapshots(client);
    let vs_name = format!("{prefix}-snap");

    // Inject the real-world transient failure: not ready + a 409-conflict error.
    inject_vs_status(
        &vs_api,
        &vs_name,
        serde_json::json!({
            "readyToUse": false,
            "error": { "message": TRANSIENT_409, "time": "2026-07-04T18:30:00Z" },
        }),
    )
    .await?;

    // The operator must OBSERVE the error and still classify staging as a WAIT:
    // SourceStaged=False with reason WaitingForVolumeSnapshot and the error text
    // surfaced in the message. Pre-fix code set reason VolumeSnapshotFailed +
    // phase Failed here, so this wait is the regression trip-wire.
    wait_until(
        "operator observes the VS error as a transient wait",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&backups, prefix).await;
            let cond = s
                .get("conditions")
                .and_then(|c| c.as_array())
                .and_then(|a| {
                    a.iter()
                        .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("SourceStaged"))
                })
                .cloned();
            Ok(cond.filter(|c| {
                c.get("status").and_then(|v| v.as_str()) == Some("False")
                    && c.get("reason").and_then(|v| v.as_str()) == Some("WaitingForVolumeSnapshot")
                    && c.get("message")
                        .and_then(|v| v.as_str())
                        .is_some_and(|m| m.contains("the object has been modified"))
            }))
        },
    )
    .await
    .context("the VS error must be observed as WaitingForVolumeSnapshot, not a failure")?;

    // The phase must still be Pending — the whole point of #198.
    let phase = status_json(&backups, prefix)
        .await
        .get("phase")
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    ensure!(
        phase == "Pending",
        "a transient VS error must hold the Snapshot Pending, got phase {phase:?}"
    );

    // The error "clears" (as external-snapshotter does) and the VS becomes ready.
    vs_api
        .patch_status(
            &vs_name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "status": { "readyToUse": true, "restoreSize": "64Mi", "error": null },
            })),
        )
        .await
        .context("mark VolumeSnapshot ready")?;

    // Staging RECOVERS: the operator accepts the now-ready VS, drops the transient
    // error, and advances PAST the VolumeSnapshot wait to provision the staged PVC.
    // It cannot reach `SourceStaged=True` here: this synthetic VS has no backing
    // VolumeSnapshotContent (the snapshot-controller is quiesced), so the CSI restore
    // has nothing to copy and the staged PVC never binds — the #223 staged-PVC bind
    // gate therefore holds `SourceStaged=False` with reason `WaitingForStagedPvcBind`.
    // Reaching that reason IS the recovery signal for #198: pre-fix code terminally
    // `Failed` the Snapshot on the transient error and never got past the VS wait.
    // (A real snapshot binds and reaches `SourceStaged=True`; copy_methods.rs covers
    // that path.)
    wait_until(
        "staging recovers past the transient VS error to the staged-PVC bind gate",
        default_timeout(),
        poll_interval(),
        || async {
            let advanced = status_json(&backups, prefix)
                .await
                .get("conditions")
                .and_then(|c| c.as_array())
                .and_then(|a| {
                    a.iter()
                        .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("SourceStaged"))
                })
                .is_some_and(|c| {
                    c.get("status").and_then(|v| v.as_str()) == Some("False")
                        && c.get("reason").and_then(|v| v.as_str())
                            == Some("WaitingForStagedPvcBind")
                });
            Ok(advanced.then_some(()))
        },
    )
    .await
    .context("staging must recover past the transient VS error once the VS is ready")?;

    // The recovery is real: the operator got past the VS wait and provisioned the
    // staged PVC, and the transient error did NOT push the Snapshot terminal — it is
    // still `Pending` (the whole point of #198).
    let staged = pvcs.get_opt(&format!("{prefix}-src")).await?;
    ensure!(
        staged.is_some(),
        "the staged PVC must exist once staging recovered past the VS error"
    );
    let phase = status_json(&backups, prefix)
        .await
        .get("phase")
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    ensure!(
        phase == "Pending",
        "a recovered transient VS error must hold the Snapshot Pending (not Failed), \
         got {phase:?}"
    );

    // #695: the whole wait happened inside the staging deadline, so it is an
    // expected wait — announced as a `Normal` Event named by its reason, never
    // the `Warning` `MissingDependency` it used to publish on every poll (which
    // doctor's recent-warnings check then flagged on a run that succeeded).
    let events: Api<Event> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let regarding_backup = |e: &Event| {
        e.regarding.as_ref().is_some_and(|r| {
            r.kind.as_deref() == Some("Snapshot") && r.name.as_deref() == Some(prefix)
        })
    };
    wait_until(
        "the in-deadline staging wait is announced as a Normal Event",
        default_timeout(),
        poll_interval(),
        || async {
            let list = events.list(&ListParams::default()).await?;
            Ok(list
                .items
                .into_iter()
                .find(|e| {
                    regarding_backup(e)
                        && e.type_.as_deref() == Some("Normal")
                        && e.reason.as_deref() == Some("WaitingForVolumeSnapshot")
                })
                .map(|_| ()))
        },
    )
    .await
    .context("an in-deadline staging wait must publish a Normal WaitingForVolumeSnapshot Event")?;
    let warnings: Vec<String> = events
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|e| regarding_backup(e) && e.type_.as_deref() == Some("Warning"))
        .map(|e| {
            format!(
                "{}: {}",
                e.reason.unwrap_or_default(),
                e.note.unwrap_or_default()
            )
        })
        .collect();
    ensure!(
        warnings.is_empty(),
        "a staging wait inside its deadline must publish no Warning Event, got: {warnings:?}"
    );
    Ok(())
}
