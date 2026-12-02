//! A restore whose snapshot is missing: fail vs continue, and waiting for a late one.

use super::*;

/// `onMissingSnapshot` semantics (ADR §4.6 G7): an explicit `snapshotRef` to a
/// nonexistent Snapshot fails closed; `fromPolicy` with no snapshots defaults to
/// Continue (deploy-or-restore) and completes cleanly; an explicit `Fail` on
/// `fromPolicy` overrides the default.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_missing_snapshot_fail_vs_continue() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // (a) snapshotRef to a Snapshot that doesn't exist → fail closed.
    let fail_name = "e2e-r-missing-fail";
    cleanup_restore(&restores, fail_name).await;
    let restore = restore_json(
        fail_name,
        serde_json::json!({ "source": { "snapshotRef": { "name": "e2e-r-no-such" } } }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create missing-snapshotRef Restore");
    wait_phase(&restores, fail_name, "Failed")
        .await
        .expect("missing snapshotRef must fail closed");
    let s = status_json(&restores, fail_name).await;
    assert_eq!(
        condition_field(&s, "Resolved", "reason").as_deref(),
        Some("SnapshotNotFound"),
        "status: {s}"
    );
    // kstatus (ADR-0005 §2): a Failed Restore is terminal → Stalled, not Ready.
    assert_eq!(
        condition_field(&s, "Stalled", "status").as_deref(),
        Some("True"),
        "status: {s}"
    );
    assert_eq!(
        condition_field(&s, "Ready", "status").as_deref(),
        Some("False"),
        "status: {s}"
    );
    cleanup_restore(&restores, fail_name).await;

    // A policy with NO snapshots: same repo/source, fresh name → fresh identity.
    let empty_cfg = "e2e-r-empty-cfg";
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if configs.get_opt(empty_cfg).await.ok().flatten().is_none() {
        let cfg = serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "metadata": { "name": empty_cfg, "namespace": E2E_NAMESPACE },
            "spec": {
                "repository": { "kind": "Repository", "name": SEED_REPO },
                "sources": [ { "pvc": { "name": "e2e-src" } } ],
                // e2e-src is a statically-provisioned (non-CSI) hostPath PVC;
                // copyMethod now defaults to Snapshot, which would fail preflight.
                "copyMethod": "Direct"
            }
        });
        let _ = configs.create(&PostParams::default(), &cr(cfg)).await;
    }

    // (b) fromPolicy with no snapshots → default Continue (deploy-or-restore).
    let cont_name = "e2e-r-missing-continue";
    cleanup_restore(&restores, cont_name).await;
    let restore = restore_json(
        cont_name,
        serde_json::json!({ "source": { "fromPolicy": { "name": empty_cfg } } }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create deploy-or-restore Restore");
    wait_phase(&restores, cont_name, "Completed")
        .await
        .expect("fromPolicy with no snapshots must Continue (deploy-or-restore)");
    let s = status_json(&restores, cont_name).await;
    assert_eq!(
        condition_field(&s, "Resolved", "reason").as_deref(),
        Some("NoSnapshotContinue"),
        "status: {s}"
    );
    // kstatus: deploy-or-restore completed cleanly → Ready.
    assert_eq!(
        condition_field(&s, "Ready", "status").as_deref(),
        Some("True"),
        "status: {s}"
    );
    // Deploy-or-restore must actually PROVISION the empty volume, not just mark Completed:
    // the operator-created `target.pvc` must now exist (the bug: it never was created).
    let dst = format!("{cont_name}-dst");
    let dst_pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    assert!(
        dst_pvcs
            .get_opt(&dst)
            .await
            .expect("get target PVC")
            .is_some(),
        "deploy-or-restore must create the empty target PVC {dst}"
    );
    cleanup_restore(&restores, cont_name).await;
    let _ = dst_pvcs.delete(&dst, &DeleteParams::default()).await;

    // (c) explicit onMissingSnapshot: Fail overrides the fromPolicy default.
    let strict_name = "e2e-r-missing-strict";
    cleanup_restore(&restores, strict_name).await;
    let restore = restore_json(
        strict_name,
        serde_json::json!({
            "source": { "fromPolicy": { "name": empty_cfg } },
            "policy": { "onMissingSnapshot": "Fail" }
        }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create strict deploy-or-restore Restore");
    wait_phase(&restores, strict_name, "Failed")
        .await
        .expect("explicit onMissingSnapshot: Fail must override the fromPolicy default");
    cleanup_restore(&restores, strict_name).await;
    let _ = configs.delete(empty_cfg, &DeleteParams::default()).await;
}

/// `policy.waitTimeout` keeps a restore WAITING (not Failed) while the source
/// snapshot has not appeared yet, then proceeds once it does. Fails on the buggy
/// code where waitTimeout was inert: the restore would go straight to Failed.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_wait_timeout_waits_for_late_snapshot() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-wait";
    let late_backup = "e2e-r-late";
    cleanup_restore(&restores, name).await;
    let _ = backups.delete(late_backup, &DeleteParams::default()).await;

    // waitTimeout far beyond the harness timeout: the restore must never Fail
    // during this test — the window-expiry decision itself is unit-tested.
    let restore = restore_json(
        name,
        serde_json::json!({
            "source": { "snapshotRef": { "name": late_backup } },
            "policy": { "waitTimeout": "10m" }
        }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create waiting Restore");

    // It reports WaitingForSnapshot instead of failing.
    wait_until(
        &format!("{name} reason=WaitingForSnapshot"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&restores, name).await;
            Ok(
                (condition_field(&s, "Resolved", "reason").as_deref()
                    == Some("WaitingForSnapshot"))
                .then_some(()),
            )
        },
    )
    .await
    .expect("restore should wait for the snapshot, not fail");
    let s = status_json(&restores, name).await;
    assert_eq!(
        s.get("phase").and_then(|v| v.as_str()),
        Some("Pending"),
        "a waiting restore must sit Pending, not Failed; status: {s}"
    );

    // The snapshot appears late → the restore picks it up and completes.
    let backup = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": late_backup, "namespace": E2E_NAMESPACE },
        "spec": { "policyRef": { "name": SEED_CFG }, "deletionPolicy": "Retain" }
    });
    backups
        .create(&PostParams::default(), &cr(backup))
        .await
        .expect("create the late Snapshot");
    wait_phase(&backups, late_backup, "Succeeded")
        .await
        .expect("late Snapshot should succeed");
    wait_phase(&restores, name, "Completed")
        .await
        .expect("waiting restore should complete once the snapshot appears");
    cleanup_restore(&restores, name).await;
}
