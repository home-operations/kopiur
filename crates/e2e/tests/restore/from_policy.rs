//! Resolving a restore source from a policy: latest, offset, as-of and identity.

use super::*;
/// A second, strictly-newer seed snapshot for the same policy/identity — what the
/// source-mode tests (`fromPolicy` offset/asOf, `identity`) discriminate between.
const SEED_BACKUP2: &str = "e2e-r-seed2";

/// Ensure TWO seed snapshots exist for `SEED_CFG`, created strictly sequentially so
/// their kopia `endTime`s differ (`SEED_BACKUP2` is the newer one). Idempotent.
async fn ensure_seed_backups(client: &Client) {
    ensure_seed_backup(client).await;
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if backups.get_opt(SEED_BACKUP2).await.ok().flatten().is_none() {
        // seed1 already Succeeded; a short gap guarantees a distinct endTime even
        // if the second run is instant.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let backup = serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": { "name": SEED_BACKUP2, "namespace": E2E_NAMESPACE },
            "spec": { "policyRef": { "name": SEED_CFG }, "deletionPolicy": "Retain" }
        });
        let _ = backups.create(&PostParams::default(), &cr(backup)).await;
    }
    wait_phase(&backups, SEED_BACKUP2, "Succeeded")
        .await
        .expect("second seed Snapshot should reach Succeeded");
}

/// The kopia snapshot id a Succeeded `Snapshot` CR pinned to status.
async fn snapshot_kopia_id(backups: &Api<Snapshot>, name: &str) -> String {
    let s = status_json(backups, name).await;
    s.get("snapshot")
        .and_then(|i| i.get("kopiaSnapshotID"))
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("{name} should carry status.snapshot.kopiaSnapshotID"))
        .to_string()
}

// --- Restore source modes (ADR §4.6): fromPolicy / identity / asOf / offset /
// --- onMissingSnapshot / waitTimeout. Before these, only `snapshotRef` had e2e
// --- coverage, and `asOf`/`waitTimeout` were inert fields.

/// `source.fromPolicy` resolves the NEWEST snapshot for the policy's identity and
/// pins the full resolution to `status.resolved` (id + provenance), which is the
/// user-visible proof a restore never silently retargets.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_from_policy_resolves_latest_and_pins_resolution() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backups(&client).await;

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let newest = snapshot_kopia_id(&backups, SEED_BACKUP2).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-frompolicy";
    cleanup_restore(&restores, name).await;
    let restore = restore_json(
        name,
        serde_json::json!({ "source": { "fromPolicy": { "name": SEED_CFG } } }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create fromPolicy Restore");

    wait_phase(&restores, name, "Completed")
        .await
        .expect("fromPolicy restore should complete");
    let s = status_json(&restores, name).await;
    assert_eq!(
        s.get("sourceKind").and_then(|v| v.as_str()),
        Some("FromPolicy")
    );
    let resolved = s.get("resolved").cloned().unwrap_or_default();
    assert_eq!(
        resolved.get("kopiaSnapshotID").and_then(|v| v.as_str()),
        Some(newest.as_str()),
        "fromPolicy must resolve the newest snapshot and pin its id; resolved: {resolved}"
    );
    assert!(
        resolved
            .get("pinnedAt")
            .and_then(|v| v.as_str())
            .is_some_and(|p| !p.is_empty()),
        "resolution must be pinned with a timestamp; resolved: {resolved}"
    );
    assert!(
        resolved
            .get("identity")
            .and_then(|i| i.get("username"))
            .and_then(|v| v.as_str())
            .is_some_and(|u| !u.is_empty()),
        "fromPolicy must pin the identity it resolved through; resolved: {resolved}"
    );
    cleanup_restore(&restores, name).await;
}

/// `source.fromPolicy.offset: 1` selects the PREVIOUS snapshot, not the newest.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_from_policy_offset_selects_previous() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backups(&client).await;

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let previous = snapshot_kopia_id(&backups, SEED_BACKUP).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-offset";
    cleanup_restore(&restores, name).await;
    let restore = restore_json(
        name,
        serde_json::json!({ "source": { "fromPolicy": { "name": SEED_CFG, "offset": 1 } } }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create offset Restore");

    wait_phase(&restores, name, "Completed")
        .await
        .expect("offset restore should complete");
    let s = status_json(&restores, name).await;
    assert_eq!(
        s.get("resolved")
            .and_then(|r| r.get("kopiaSnapshotID"))
            .and_then(|v| v.as_str()),
        Some(previous.as_str()),
        "offset: 1 must resolve the previous snapshot, not the newest; status: {s}"
    );
    cleanup_restore(&restores, name).await;
}

/// `source.fromPolicy.asOf` selects the newest snapshot AT OR BEFORE the instant —
/// using the older seed's exact `endTime` as the boundary, so this fails if `asOf`
/// ever goes inert again (it would resolve the newest snapshot instead).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_from_policy_as_of_selects_point_in_time() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backups(&client).await;

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let older = snapshot_kopia_id(&backups, SEED_BACKUP).await;
    let older_end = status_json(&backups, SEED_BACKUP)
        .await
        .get("timing")
        .and_then(|t| t.get("endTime"))
        .and_then(|v| v.as_str())
        .expect("seed Snapshot should carry status.timing.endTime")
        .to_string();

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-asof";
    cleanup_restore(&restores, name).await;
    let restore = restore_json(
        name,
        serde_json::json!({
            "source": { "fromPolicy": { "name": SEED_CFG, "asOf": older_end } }
        }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create asOf Restore");

    wait_phase(&restores, name, "Completed")
        .await
        .expect("asOf restore should complete");
    let s = status_json(&restores, name).await;
    assert_eq!(
        s.get("resolved")
            .and_then(|r| r.get("kopiaSnapshotID"))
            .and_then(|v| v.as_str()),
        Some(older.as_str()),
        "asOf at the older seed's endTime must resolve THAT snapshot ('at or before'), \
         not the newer one; status: {s}"
    );
    cleanup_restore(&restores, name).await;
}

/// `source.identity` resolves by raw kopia identity (newest first), and an explicit
/// `snapshotID` pin wins over the listing.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_identity_source_resolves_and_pinned_id_wins() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backups(&client).await;

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let newest = snapshot_kopia_id(&backups, SEED_BACKUP2).await;
    let older = snapshot_kopia_id(&backups, SEED_BACKUP).await;
    // The identity the seeds were recorded under, read from real operator output.
    let identity = status_json(&backups, SEED_BACKUP2)
        .await
        .get("snapshot")
        .and_then(|i| i.get("identity"))
        .cloned()
        .expect("seed Snapshot should pin status.snapshot.identity");

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // (a) listing by identity resolves the newest snapshot.
    let by_identity = "e2e-r-identity";
    cleanup_restore(&restores, by_identity).await;
    let mut src = identity.clone();
    src.as_object_mut().unwrap().remove("sourcePath");
    if let Some(path) = identity.get("sourcePath") {
        src["sourcePath"] = path.clone();
    }
    let restore = restore_json(
        by_identity,
        serde_json::json!({ "source": { "identity": src } }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create identity Restore");
    wait_phase(&restores, by_identity, "Completed")
        .await
        .expect("identity restore should complete");
    let s = status_json(&restores, by_identity).await;
    assert_eq!(
        s.get("sourceKind").and_then(|v| v.as_str()),
        Some("Identity")
    );
    assert_eq!(
        s.get("resolved")
            .and_then(|r| r.get("kopiaSnapshotID"))
            .and_then(|v| v.as_str()),
        Some(newest.as_str()),
        "identity listing must resolve the newest snapshot; status: {s}"
    );
    cleanup_restore(&restores, by_identity).await;

    // (b) an explicit snapshotID pin wins over the listing.
    let by_pin = "e2e-r-identity-pin";
    cleanup_restore(&restores, by_pin).await;
    let mut pinned_src = identity.clone();
    pinned_src["snapshotID"] = serde_json::json!(older);
    let restore = restore_json(
        by_pin,
        serde_json::json!({ "source": { "identity": pinned_src } }),
    );
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create pinned identity Restore");
    wait_phase(&restores, by_pin, "Completed")
        .await
        .expect("pinned identity restore should complete");
    let s = status_json(&restores, by_pin).await;
    assert_eq!(
        s.get("resolved")
            .and_then(|r| r.get("kopiaSnapshotID"))
            .and_then(|v| v.as_str()),
        Some(older.as_str()),
        "an explicit snapshotID must win over the identity listing; status: {s}"
    );
    cleanup_restore(&restores, by_pin).await;
}
