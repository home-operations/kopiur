//! A persistent VolumeSnapshot error fails the backup at the staging deadline.

use super::*;

/// BOUNDED FAILURE: a VolumeSnapshot that is still erroring when
/// `spec.staging.timeout` passes fails the Snapshot terminally — with the specific
/// `VolumeSnapshotFailed` reason/Event, `Stalled=True`, no mover Job, and NO
/// misleading `InvalidSpec` Event (#198 defect 3).
#[tokio::test]
#[ignore = "requires the e2e harness + the CSI snapshot stack (mise run //crates/e2e:test)"]
async fn persistent_volumesnapshot_error_fails_at_the_staging_deadline() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    require_snapshot_stack(&client).await;

    let prefix = "e2e-sd-timeout";
    // Same discipline as the recover scenario: quiesce first, so the injected
    // "persistent" error can never be cleared by the real controller.
    scale_snapshot_controller(&client, 0)
        .await
        .expect("scale down snapshot-controller");
    let result = async {
        setup_scenario(
            &client,
            prefix,
            "staging-timeout",
            serde_json::json!({ "staging": { "timeout": "30s" } }),
        )
        .await?;
        timeout_body(&client, prefix).await
    }
    .await;
    let restored = scale_snapshot_controller(&client, 1).await;
    teardown_scenario(&client, prefix).await;
    restored.expect("restore snapshot-controller");
    result.expect("staging-deadline scenario");
}

async fn timeout_body(client: &kube::Client, prefix: &str) -> anyhow::Result<()> {
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let events: Api<Event> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let vs_api = volume_snapshots(client);
    let vs_name = format!("{prefix}-snap");

    // A persistent error: injected once and never cleared (the controller is down),
    // exactly what a genuinely broken class/driver looks like.
    inject_vs_status(
        &vs_api,
        &vs_name,
        serde_json::json!({
            "readyToUse": false,
            "error": { "message": TRANSIENT_409, "time": "2026-07-04T18:30:00Z" },
        }),
    )
    .await?;

    // The 30s staging deadline expires → terminal Failed.
    wait_phase(&backups, prefix, "Failed")
        .await
        .context("the Snapshot must fail once spec.staging.timeout passes")?;

    // The SourceStaged condition carries the specific reason + actionable message.
    let status = status_json(&backups, prefix).await;
    let conds = status
        .get("conditions")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    let by_type = |t: &str| {
        conds
            .iter()
            .find(|c| c.get("type").and_then(|v| v.as_str()) == Some(t))
            .cloned()
            .unwrap_or_default()
    };
    let staged = by_type("SourceStaged");
    ensure!(
        staged.get("reason").and_then(|v| v.as_str()) == Some("VolumeSnapshotFailed"),
        "expected VolumeSnapshotFailed on SourceStaged, got {staged:?}"
    );
    let msg = staged
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    ensure!(
        msg.contains("the object has been modified") && msg.contains("spec.staging.timeout"),
        "the terminal message must carry the VS error and name the knob: {msg}"
    );
    // kstatus: terminal Failed is Stalled=True in the SAME status write (no extra
    // TerminalFailed pass needed).
    ensure!(
        by_type("Stalled").get("status").and_then(|v| v.as_str()) == Some("True"),
        "a staging-deadline failure must set Stalled=True: {conds:?}"
    );

    // One-shot discipline: no mover Job was ever minted.
    ensure!(
        jobs.get_opt(prefix).await?.is_none(),
        "no mover Job may exist for a staging-failed backup"
    );

    // Events: the SPECIFIC Warning is published…
    let regarding_backup = |e: &Event| {
        e.regarding.as_ref().is_some_and(|r| {
            r.kind.as_deref() == Some("Snapshot") && r.name.as_deref() == Some(prefix)
        })
    };
    wait_until(
        "VolumeSnapshotFailed Warning Event published",
        default_timeout(),
        poll_interval(),
        || async {
            let list = events.list(&ListParams::default()).await?;
            Ok(list
                .items
                .into_iter()
                .find(|e| {
                    regarding_backup(e) && e.reason.as_deref() == Some("VolumeSnapshotFailed")
                })
                .map(|_| ()))
        },
    )
    .await
    .context("the staging failure must publish its specific Warning Event")?;
    // …and the misleading InvalidSpec one is NOT (#198 defect 3: the old path
    // returned Error::Validation, whose generic mapping said "fix the spec").
    // Anchored AFTER the Failed phase + specific Event were observed, so the absence
    // is meaningful, not a not-yet-arrived race.
    let invalid_spec = events
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|e| regarding_backup(e) && e.reason.as_deref() == Some("InvalidSpec"))
        .count();
    if invalid_spec > 0 {
        bail!(
            "a staging failure must not emit the misleading InvalidSpec Event \
             ({invalid_spec} found) — there is no spec problem to fix"
        );
    }

    // Leak regression: a staging-phase failure must REAP the VolumeSnapshot it
    // already created (the VS is applied BEFORE the readyToUse deadline is
    // evaluated). Pre-fix code never stamped `status.staged` on a staging failure,
    // so every `status.staged.is_some()` cleanup gate skipped and the VS held a
    // backend snapshot until the CR itself was deleted.
    wait_until(
        "failed staging's VolumeSnapshot reaped",
        default_timeout(),
        poll_interval(),
        || async { Ok(vs_api.get_opt(&vs_name).await?.is_none().then_some(())) },
    )
    .await
    .context("the VolumeSnapshot of a staging-failed backup must be cleaned up")?;
    // And `status.staged` records the failed stage (`ready: false`) — the gate the
    // terminal-path cleanups key on.
    let staged = status_json(&backups, prefix)
        .await
        .get("staged")
        .cloned()
        .unwrap_or_default();
    ensure!(
        staged.get("ready").and_then(|v| v.as_bool()) == Some(false),
        "status.staged must be stamped (ready: false) on a staging failure: {staged}"
    );
    Ok(())
}
