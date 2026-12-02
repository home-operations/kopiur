//! The discovered-snapshot catalog: per-identity retention bounds and out-of-band refresh.

use super::*;

/// `catalog.retain.perIdentity` bounds rows PER identity (not globally), and a
/// retain tightening expires over-cap rows without touching kopia:
/// 1. Foreign repo: identity A has 3 snapshots, identity B has 1.
/// 2. Adopt with `retain.perIdentity: 2` → 3 rows (A's 2 newest + B's 1) — a
///    global cap would have starved B (the old, pre-per-identity behavior).
/// 3. Tighten to `perIdentity: 1` (a spec change → the bootstrap recycles for a
///    fresh scan) → 2 rows, and A's surviving row is its NEWEST snapshot.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn catalog_retain_per_identity_bounds_and_expires_on_spec_change() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("provision MinIO");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    run_seeder(
        &client,
        "e2e-import-retain-seed",
        &[
            SeedStep::WipeBucket {
                bucket: "kopiur-import-retain",
            },
            SeedStep::WriteFile {
                dir: "a",
                file: "f.txt",
                content: "a1",
            },
            SeedStep::CreateRepo {
                bucket: "kopiur-import-retain",
                username: "a",
                hostname: "host-a",
            },
            SeedStep::Snapshot { dir: "a" },
            SeedStep::WriteFile {
                dir: "a",
                file: "f.txt",
                content: "a2",
            },
            SeedStep::Snapshot { dir: "a" },
            SeedStep::WriteFile {
                dir: "a",
                file: "f.txt",
                content: "a3",
            },
            SeedStep::Snapshot { dir: "a" },
            SeedStep::ConnectRepo {
                bucket: "kopiur-import-retain",
                username: "b",
                hostname: "host-b",
            },
            SeedStep::WriteFile {
                dir: "b",
                file: "g.txt",
                content: "b1",
            },
            SeedStep::Snapshot { dir: "b" },
        ],
    )
    .await;

    repos
        .create(
            &PostParams::default(),
            &cr(import_repository_json(
                "e2e-import-retain",
                "kopiur-import-retain",
                false,
                Some(serde_json::json!({ "retain": { "perIdentity": 2 } })),
            )),
        )
        .await
        .expect("create adopting Repository with retain bounds");
    wait_phase(&repos, "e2e-import-retain", "Ready")
        .await
        .expect("Repository should adopt to Ready");
    // PER identity: 2 of A's 3, plus B's single one — 3 rows, not 2.
    wait_discovered_count(&repos, "e2e-import-retain", 3)
        .await
        .expect("perIdentity=2 keeps 2 of identity A + 1 of identity B (per-identity, not global)");

    let repo_uid = repos
        .get("e2e-import-retain")
        .await
        .expect("get Repository")
        .uid()
        .expect("uid");
    let rows = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
        .await
        .expect("list discovered Snapshots");
    let a_rows = rows
        .iter()
        .filter(|r| row_identity(r) == "a@host-a:/data/a")
        .count();
    let b_rows = rows
        .iter()
        .filter(|r| row_identity(r) == "b@host-b:/data/b")
        .count();
    assert_eq!((a_rows, b_rows), (2, 1), "2 of A + 1 of B");
    // A's newest two survived the cap; remember the newest for the tighten step.
    let newest_a_end = rows
        .iter()
        .filter(|r| row_identity(r) == "a@host-a:/data/a")
        .map(row_end_time)
        .max()
        .expect("A has rows");

    // Tighten to perIdentity: 1 — the spec change recycles the finished
    // bootstrap Job, the rescan expires the over-cap rows (CRs only).
    repos
        .patch(
            "e2e-import-retain",
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "catalog": { "retain": { "perIdentity": 1 } } }
            })),
        )
        .await
        .expect("tighten retain.perIdentity");
    wait_discovered_count(&repos, "e2e-import-retain", 2)
        .await
        .expect("tightening perIdentity to 1 should expire the over-cap rows");
    let rows = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
        .await
        .expect("list discovered Snapshots");
    let surviving_a: Vec<&Snapshot> = rows
        .iter()
        .filter(|r| row_identity(r) == "a@host-a:/data/a")
        .collect();
    assert_eq!(surviving_a.len(), 1, "one A row survives");
    assert_eq!(
        row_end_time(surviving_a[0]),
        newest_a_end,
        "the survivor is identity A's NEWEST snapshot"
    );
}

/// `catalog.refreshInterval`: a Ready repository keeps watching its repository —
/// and never duplicates its own produced snapshots as discovered rows:
/// 1. kopiur creates a fresh repo (`create: true`, `refreshInterval: 30s`) and
///    runs a normal scheduled-style backup through a SnapshotPolicy → the
///    repository's only snapshot is kopiur-produced.
/// 2. After a refresh cycle passes (the finished bootstrap Job is recycled for a
///    fresh listing), the produced snapshot must NOT appear as a discovered row
///    (`discoveredBackupCount == 0`) — the duplicate-on-rescan regression guard.
/// 3. A foreign writer then connects OUT-OF-BAND and snapshots under a new
///    identity → within the refresh cadence a discovered row appears, foreign
///    identity intact, without re-creating or disturbing the repository.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn catalog_refresh_discovers_out_of_band_snapshots_and_never_duplicates_produced() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + source PVC");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<kopiur_api::SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Make the bucket pristine so counts are exact on reused clusters.
    run_seeder(
        &client,
        "e2e-import-refresh-wipe",
        &[SeedStep::WipeBucket {
            bucket: "kopiur-import-refresh",
        }],
    )
    .await;

    repos
        .create(
            &PostParams::default(),
            &cr(import_repository_json(
                "e2e-import-refresh",
                "kopiur-import-refresh",
                true,
                Some(serde_json::json!({ "periodicRefresh": true, "refreshInterval": "30s" })),
            )),
        )
        .await
        .expect("create Repository with a fast refresh");
    wait_phase(&repos, "e2e-import-refresh", "Ready")
        .await
        .expect("Repository should bootstrap to Ready");

    // 1. A kopiur-produced snapshot.
    policies
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "SnapshotPolicy",
                "metadata": { "name": "e2e-import-refresh-pol", "namespace": E2E_NAMESPACE },
                "spec": {
                    "repository": { "kind": "Repository", "name": "e2e-import-refresh" },
                    "sources": [ { "pvc": { "name": consts::PVC_SRC } } ],
                    // PVC_SRC is a statically-provisioned (non-CSI) hostPath PVC;
                    // copyMethod now defaults to Snapshot, which would fail preflight.
                    "copyMethod": "Direct",
                    "retention": { "keepLatest": 5 }
                }
            })),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Snapshot",
                "metadata": { "name": "e2e-import-refresh-snap", "namespace": E2E_NAMESPACE },
                "spec": { "policyRef": { "name": "e2e-import-refresh-pol" } }
            })),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, "e2e-import-refresh-snap", "Succeeded")
        .await
        .expect("produced Snapshot should succeed");
    let produced_at = chrono::Utc::now();

    // 2. Wait for a refresh cycle that SAW the produced snapshot (lastRefreshAt
    //    after its completion), then assert it was not duplicated as discovered.
    //    On the pre-refresh code this wait times out (object-store repos never
    //    re-scanned); on the pre-dedup code the count comes back 1.
    wait_until(
        "a catalog refresh ran after the produced snapshot",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, "e2e-import-refresh").await;
            let refreshed = s
                .pointer("/catalog/lastRefreshAt")
                .and_then(|v| v.as_str())
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .is_some_and(|t| t.with_timezone(&chrono::Utc) > produced_at);
            Ok(refreshed.then_some(()))
        },
    )
    .await
    .expect("catalog.refreshInterval=30s must re-scan after the backup");
    let s = status_json(&repos, "e2e-import-refresh").await;
    assert_eq!(
        s.pointer("/catalog/discoveredBackupCount")
            .and_then(|v| v.as_i64()),
        Some(0),
        "a kopiur-produced snapshot must NEVER come back as a discovered row: {s}"
    );

    // 3. Foreign out-of-band writer (connect, not create) under a new identity.
    run_seeder(
        &client,
        "e2e-import-refresh-seed",
        &[
            SeedStep::WriteFile {
                dir: "oob",
                file: "late.txt",
                content: "out-of-band",
            },
            SeedStep::ConnectRepo {
                bucket: "kopiur-import-refresh",
                username: "drifter",
                hostname: "elsewhere",
            },
            SeedStep::Snapshot { dir: "oob" },
        ],
    )
    .await;
    wait_discovered_count(&repos, "e2e-import-refresh", 1)
        .await
        .expect("the out-of-band snapshot should be discovered on the next refresh");
    let repo_uid = repos
        .get("e2e-import-refresh")
        .await
        .expect("get Repository")
        .uid()
        .expect("uid");
    let rows = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
        .await
        .expect("list discovered Snapshots");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        row_identity(&rows[0]),
        "drifter@elsewhere:/data/oob",
        "the out-of-band identity is preserved"
    );
    // The repository itself was refreshed, never re-created.
    let s = status_json(&repos, "e2e-import-refresh").await;
    assert_eq!(
        s.get("phase").and_then(|v| v.as_str()),
        Some("Ready"),
        "refresh cycles must not disturb readiness: {s}"
    );
}
