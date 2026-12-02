//! Importing a foreign S3 repository: adopt, discover, restore, and retain on delete.

use super::*;

/// The headline import scenario, end-to-end:
/// 1. RAW kopia seeds a repository in MinIO under TWO foreign identities —
///    `legacy@import-host:/data/app` (two snapshots: v1 then v2 content) and
///    `other@other-app:/data/cfg` (one snapshot). kopiur never saw any of it.
/// 2. A `Repository` with `create.enabled: false` adopts it → `Ready` +
///    "connected to the existing repository", and materializes EXACTLY 3
///    `origin: discovered` Snapshot CRs carrying the foreign identities, real
///    kopia ids, snapshot timing, and a FORCED `deletionPolicy: Retain`.
/// 3. A `Restore` from the OLDER discovered snapshot (snapshotRef → an
///    operator-created PVC) completes and the restored bytes are the v1
///    content — snapshot-id-precise, not just "some snapshot".
/// 4. Deleting a discovered Snapshot CR deletes ONLY the CR: a second adopting
///    `Repository` still discovers all 3 snapshots (the kopia data survived).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn s3_foreign_import_adopt_discover_restore_and_retain_on_delete() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("provision MinIO");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // 1. Foreign writer: repo + 3 snapshots under 2 identities, NO kopiur involved.
    run_seeder(
        &client,
        "e2e-import-seed",
        &[
            SeedStep::WipeBucket {
                bucket: "kopiur-import",
            },
            SeedStep::WriteFile {
                dir: "app",
                file: "hello.txt",
                content: "foreign-data-v1",
            },
            SeedStep::CreateRepo {
                bucket: "kopiur-import",
                username: "legacy",
                hostname: "import-host",
            },
            SeedStep::Snapshot { dir: "app" },
            SeedStep::WriteFile {
                dir: "app",
                file: "hello.txt",
                content: "foreign-data-v2",
            },
            SeedStep::Snapshot { dir: "app" },
            SeedStep::ConnectRepo {
                bucket: "kopiur-import",
                username: "other",
                hostname: "other-app",
            },
            SeedStep::WriteFile {
                dir: "cfg",
                file: "app.conf",
                content: "key equals value",
            },
            SeedStep::Snapshot { dir: "cfg" },
        ],
    )
    .await;

    // 2. Adopt (create: false) → Ready + the full discovered catalog.
    repos
        .create(
            &PostParams::default(),
            &cr(import_repository_json(
                "e2e-import",
                "kopiur-import",
                false,
                None,
            )),
        )
        .await
        .expect("create adopting Repository");
    wait_phase(&repos, "e2e-import", "Ready")
        .await
        .expect("adopting Repository should reach Ready (connect, no create)");
    wait_discovered_count(&repos, "e2e-import", 3)
        .await
        .expect("all 3 foreign snapshots should materialize as discovered Snapshots");

    let repo_uid = repos
        .get("e2e-import")
        .await
        .expect("get Repository")
        .uid()
        .expect("Repository has a uid");
    let rows = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
        .await
        .expect("list discovered Snapshots");
    assert_eq!(rows.len(), 3, "exactly one row per foreign snapshot");
    for row in &rows {
        let v = serde_json::to_value(row).unwrap();
        assert!(
            row.name_any().starts_with("e2e-import-disc-"),
            "row name is repo-scoped: {}",
            row.name_any()
        );
        assert_eq!(
            v.pointer("/spec/deletionPolicy").and_then(|x| x.as_str()),
            Some("Retain"),
            "discovered rows are FORCED Retain (the operator never deletes a \
             discovered kopia snapshot): {v}"
        );
        assert_eq!(
            v.pointer("/status/phase").and_then(|x| x.as_str()),
            Some("Discovered"),
            "{v}"
        );
        assert_eq!(
            v.pointer("/status/origin").and_then(|x| x.as_str()),
            Some("discovered"),
            "{v}"
        );
        assert!(
            v.pointer("/status/snapshot/kopiaSnapshotID")
                .and_then(|x| x.as_str())
                .is_some_and(|s| !s.is_empty()),
            "a discovered row carries the real kopia snapshot id: {v}"
        );
        assert!(
            !row_end_time(row).is_empty(),
            "a discovered row records the snapshot's timing: {v}"
        );
        // The repo CR owns its rows (GC on repo delete).
        assert!(
            v.pointer("/metadata/ownerReferences/0/kind")
                .and_then(|x| x.as_str())
                == Some("Repository"),
            "{v}"
        );
    }
    let mut identities: Vec<String> = rows.iter().map(row_identity).collect();
    identities.sort();
    assert_eq!(
        identities,
        vec![
            "legacy@import-host:/data/app".to_string(),
            "legacy@import-host:/data/app".to_string(),
            "other@other-app:/data/cfg".to_string(),
        ],
        "the FOREIGN identities are preserved verbatim"
    );

    // 3. Restore the OLDER legacy snapshot — must yield the v1 bytes.
    let mut legacy: Vec<&Snapshot> = rows
        .iter()
        .filter(|r| row_identity(r) == "legacy@import-host:/data/app")
        .collect();
    legacy.sort_by_key(|r| row_end_time(r));
    let older = legacy[0].name_any();
    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": "e2e-import-restore", "namespace": E2E_NAMESPACE },
                "spec": {
                    "repository": { "kind": "Repository", "name": "e2e-import" },
                    "source": { "snapshotRef": { "name": older } },
                    "target": { "pvc": { "name": "e2e-import-restored", "capacity": "100Mi" } }
                }
            })),
        )
        .await
        .expect("create Restore from the discovered snapshot");
    wait_phase(&restores, "e2e-import-restore", "Completed")
        .await
        .expect("Restore from a discovered (foreign) snapshot should complete");

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let reader = builders::one_shot_pod(
        E2E_NAMESPACE,
        "e2e-import-reader",
        &[
            "sh",
            "-c",
            // v1 exactly: restoring the OLDER snapshot must not yield v2.
            "test \"$(cat /restore/hello.txt)\" = foreign-data-v1",
        ],
        &[("e2e-import-restored", "/restore")],
    );
    pods.create(&PostParams::default(), &reader)
        .await
        .expect("create reader pod");
    wait::pod_succeeded(&client, E2E_NAMESPACE, "e2e-import-reader")
        .await
        .expect("restored PVC must hold the foreign v1 bytes, byte-exact");

    // 4. Deleting a discovered CR deletes ONLY the CR (forced Retain): a fresh
    //    adopting Repository still sees all 3 snapshots in the store.
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    backups
        .delete(&older, &DeleteParams::default())
        .await
        .expect("delete a discovered Snapshot CR");
    wait_until(
        "the discovered CR is fully deleted (finalizer released without touching kopia)",
        default_timeout(),
        poll_interval(),
        || async { Ok(backups.get_opt(&older).await?.is_none().then_some(())) },
    )
    .await
    .expect("discovered CR should delete cleanly");

    repos
        .create(
            &PostParams::default(),
            &cr(import_repository_json(
                "e2e-import-readopt",
                "kopiur-import",
                false,
                None,
            )),
        )
        .await
        .expect("create re-adopting Repository");
    wait_phase(&repos, "e2e-import-readopt", "Ready")
        .await
        .expect("re-adopting Repository should reach Ready");
    wait_discovered_count(&repos, "e2e-import-readopt", 3)
        .await
        .expect("all 3 kopia snapshots must still exist after the CR delete (Retain)");
}
