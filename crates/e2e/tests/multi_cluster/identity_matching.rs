//! Identity matching across clusters: the foreign-fallback flip and the
//! same-path/different-identity guard.

use super::*;

/// The `username@hostname:path` identity recorded on a discovered Snapshot.
fn row_identity(s: &Snapshot) -> String {
    let v = serde_json::to_value(s).unwrap_or_default();
    let id = v
        .pointer("/status/snapshot/identity")
        .cloned()
        .unwrap_or_default();
    format!(
        "{}@{}:{}",
        id.get("username").and_then(|x| x.as_str()).unwrap_or(""),
        id.get("hostname").and_then(|x| x.as_str()).unwrap_or(""),
        id.get("sourcePath").and_then(|x| x.as_str()).unwrap_or(""),
    )
}

/// (e) `catalog.foreignSnapshots: Ignore` (+ a cluster identity) drops foreign
/// rows; flipping to `fallbackNamespace` + `Fallback` on a spec change
/// materializes them retroactively into the fallback namespace on that SAME
/// deterministic rescan — and a foreign row, once visible, restores byte-exact
/// via `Restore.spec.source.identity` (the raw `username@hostname` — no
/// `Snapshot` CR needed).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn foreign_fallback_flip_materializes_on_spec_change() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::WorkloadNs])
        .await
        .expect("provision MinIO + workload namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());

    let name = "e2e-mc-e";
    let bucket = "kopiur-mc-e";
    let foreign_username = "drifter";
    let foreign_hostname = format!("{}.west", consts::WORKLOAD_NS);

    crepos
        .create(
            &PostParams::default(),
            &cr(crepo_json(
                name,
                bucket,
                "east",
                // BOTH namespaces: the workload ns (the foreign hostname's
                // namespace part — irrelevant to tenancy, ForeignCluster
                // classification precedes it, but kept for realism) AND the
                // operator ns — the fallback namespace, where the Restore
                // below lives. Placement INTO fallbackNamespace needs no
                // tenancy, but a consumer CR (the Restore) referencing this
                // ClusterRepository from there does.
                serde_json::json!({ "list": [consts::WORKLOAD_NS, E2E_NAMESPACE] }),
                true,
                false,
                Some(serde_json::json!({ "foreignSnapshots": "Ignore" })),
            )),
        )
        .await
        .expect("create ClusterRepository (foreignSnapshots: Ignore)");
    wait_phase(&crepos, name, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    // NO WipeBucket: kopiur (create: true, above) already created the
    // repository here — the seeder only CONNECTS to it.
    run_seeder(
        &client,
        "e2e-mc-e-seed",
        &[
            SeedStep::WriteFile {
                dir: "stray",
                file: "g.txt",
                content: "foreign-fallback-data",
            },
            SeedStep::ConnectRepo {
                bucket,
                username: foreign_username,
                hostname: &foreign_hostname,
            },
            SeedStep::Snapshot { dir: "stray" },
        ],
    )
    .await;

    // Scan #1, under `Ignore`: the foreign row is counted, never materialized.
    bump_catalog(&crepos, name, 3650).await;
    wait_until(
        "the foreign snapshot is ignored under foreignSnapshots: Ignore",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&crepos, name).await;
            let foreign = s
                .pointer("/catalog/foreignSnapshotCount")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let discovered = s
                .pointer("/catalog/discoveredBackupCount")
                .and_then(|v| v.as_i64())
                .unwrap_or(-1);
            Ok((foreign >= 1 && discovered == 0).then_some(()))
        },
    )
    .await
    .expect("the foreign snapshot must be counted, never discovered, under Ignore");

    // Flip to Fallback + set fallbackNamespace in ONE patch (both are required
    // together — adopting a cluster identity while a fallback namespace is
    // already configured must never silently change what it does) — this
    // spec change IS scan #2's deterministic trigger.
    crepos
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "catalog": {
                    "fallbackNamespace": E2E_NAMESPACE,
                    "foreignSnapshots": "Fallback"
                } }
            })),
        )
        .await
        .expect("flip to Fallback + set fallbackNamespace");
    wait_discovered_count(&crepos, name, 1).await;

    let repo_uid = crepos
        .get(name)
        .await
        .expect("get ClusterRepository")
        .uid()
        .expect("uid");
    let rows = discovered_rows(&client, E2E_NAMESPACE, &repo_uid).await;
    assert_eq!(
        rows.len(),
        1,
        "the foreign row must materialize into catalog.fallbackNamespace"
    );
    assert_eq!(
        row_identity(&rows[0]),
        format!("{foreign_username}@{foreign_hostname}:/data/stray")
    );

    // Restore it via raw identity — no Snapshot CR exists for this row's
    // origin, only the discovered CR the scan above just created.
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": "e2e-mc-e-restore", "namespace": E2E_NAMESPACE },
                "spec": {
                    "repository": { "kind": "ClusterRepository", "name": name },
                    "source": { "identity": {
                        "username": foreign_username,
                        "hostname": foreign_hostname,
                        "sourcePath": "/data/stray"
                    } },
                    "target": { "pvc": { "name": "e2e-mc-e-restored", "capacity": "100Mi" } }
                }
            })),
        )
        .await
        .expect("create identity-sourced Restore");
    wait_phase(&restores, "e2e-mc-e-restore", "Completed")
        .await
        .expect("the identity-sourced Restore should complete");

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let reader = builders::one_shot_pod(
        E2E_NAMESPACE,
        "e2e-mc-e-reader",
        &[
            "sh",
            "-c",
            "test \"$(cat /restore/g.txt)\" = foreign-fallback-data",
        ],
        &[("e2e-mc-e-restored", "/restore")],
    );
    pods.create(&PostParams::default(), &reader)
        .await
        .expect("create reader pod");
    wait::pod_succeeded(&client, E2E_NAMESPACE, "e2e-mc-e-reader")
        .await
        .expect("the restored PVC must hold the foreign snapshot's exact bytes");

    let _ = restores
        .delete("e2e-mc-e-restore", &DeleteParams::default())
        .await;
    let _ = crepos.delete(name, &DeleteParams::default()).await;
}

/// (f) M0a regression at the e2e tier: two namespaces, each with a
/// SAME-NAMED PVC backed up to the SAME shared repository under distinct
/// cluster-qualified identities (`<nsA>.east` / `<nsB>.east` — same
/// `/pvc/<name>` kopia source path). Deleting nsA's `Snapshot` CR
/// (`deletionPolicy: Delete`) must delete ONLY nsA's kopia snapshot: nsB's
/// snapshot — sharing the exact same path, differing only by identity
/// hostname — must survive and still restore.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn same_path_different_identity_is_never_matched() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("provision MinIO");
    let client = world.client().clone();

    const NSA: &str = "kopiur-e2e-mc-f-a";
    const NSB: &str = "kopiur-e2e-mc-f-b";
    ensure_namespace(&client, NSA)
        .await
        .expect("create namespace A");
    ensure_namespace(&client, NSB)
        .await
        .expect("create namespace B");

    // Each namespace gets its OWN hostPath PV (a PV binds exactly one PVC at a
    // time) over the SAME seeded source dir, bound to a PVC of the SAME NAME
    // in both namespaces — the "same path" half of the regression: both
    // resolve to the identical kopia sourcePath `/pvc/<PVC_SRC>`.
    apply::apply_all(
        &client,
        &[
            builders::hostpath_pv("kopiur-e2e-mc-f-a-src", consts::HOSTPATH_SRC, "1Gi").into(),
            builders::static_pvc(NSA, consts::PVC_SRC, "kopiur-e2e-mc-f-a-src", "1Gi").into(),
            builders::hostpath_pv("kopiur-e2e-mc-f-b-src", consts::HOSTPATH_SRC, "1Gi").into(),
            builders::static_pvc(NSB, consts::PVC_SRC, "kopiur-e2e-mc-f-b-src", "1Gi").into(),
        ],
    )
    .await
    .expect("provision two namespaces with a same-named source PVC");
    let s3_creds = [
        (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
        (consts::KEY_AWS_ACCESS_KEY_ID, consts::MINIO_USER),
        (consts::KEY_AWS_SECRET_ACCESS_KEY, consts::MINIO_PASS),
    ];
    apply_secret(&client, NSA, consts::SECRET_S3_CREDS, &s3_creds)
        .await
        .expect("seed S3 creds in namespace A");
    apply_secret(&client, NSB, consts::SECRET_S3_CREDS, &s3_creds)
        .await
        .expect("seed S3 creds in namespace B");

    let name = "e2e-mc-f";
    let bucket = "kopiur-mc-f";
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    crepos
        .create(
            &PostParams::default(),
            &cr(crepo_json(
                name,
                bucket,
                "east",
                serde_json::json!({ "list": [NSA, NSB] }),
                true,
                false,
                None,
            )),
        )
        .await
        .expect("create ClusterRepository");
    wait_phase(&crepos, name, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    let policy_json = |ns: &str, pname: &str| {
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "metadata": { "name": pname, "namespace": ns },
            "spec": {
                "repository": { "kind": "ClusterRepository", "name": name },
                "sources": [ { "pvc": { "name": consts::PVC_SRC } } ],
                "copyMethod": "Direct",
                "retention": { "keepLatest": 5 }
            }
        })
    };
    let policies_a: Api<SnapshotPolicy> = Api::namespaced(client.clone(), NSA);
    let policies_b: Api<SnapshotPolicy> = Api::namespaced(client.clone(), NSB);
    policies_a
        .create(&PostParams::default(), &cr(policy_json(NSA, "pol-a")))
        .await
        .expect("create SnapshotPolicy in namespace A");
    policies_b
        .create(&PostParams::default(), &cr(policy_json(NSB, "pol-b")))
        .await
        .expect("create SnapshotPolicy in namespace B");

    let backup_json = |ns: &str, bname: &str, policy: &str| {
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": { "name": bname, "namespace": ns },
            "spec": { "policyRef": { "name": policy }, "deletionPolicy": "Delete" }
        })
    };
    let backups_a: Api<Snapshot> = Api::namespaced(client.clone(), NSA);
    let backups_b: Api<Snapshot> = Api::namespaced(client.clone(), NSB);
    backups_a
        .create(
            &PostParams::default(),
            &cr(backup_json(NSA, "snap-a", "pol-a")),
        )
        .await
        .expect("create Snapshot in namespace A");
    wait_phase(&backups_a, "snap-a", "Succeeded")
        .await
        .expect("namespace A's Snapshot should succeed");
    backups_b
        .create(
            &PostParams::default(),
            &cr(backup_json(NSB, "snap-b", "pol-b")),
        )
        .await
        .expect("create Snapshot in namespace B");
    wait_phase(&backups_b, "snap-b", "Succeeded")
        .await
        .expect("namespace B's Snapshot should succeed");

    // Delete nsA's Snapshot CR (deletionPolicy: Delete) — its finalizer
    // deletes ONLY nsA's kopia snapshot (by its pinned id).
    backups_a
        .delete("snap-a", &DeleteParams::default())
        .await
        .expect("delete namespace A's Snapshot CR");
    wait_until(
        "namespace A's Snapshot CR is fully deleted",
        default_timeout(),
        poll_interval(),
        || async { Ok(backups_a.get_opt("snap-a").await?.is_none().then_some(())) },
    )
    .await
    .expect("namespace A's Snapshot CR should delete cleanly");

    // nsB's kopia snapshot — sharing the EXACT same path, distinguished only
    // by identity hostname — must have survived: its Snapshot CR still
    // restores.
    let restores: Api<Restore> = Api::namespaced(client.clone(), NSB);
    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": "e2e-mc-f-restore", "namespace": NSB },
                "spec": {
                    "repository": { "kind": "ClusterRepository", "name": name },
                    "source": { "snapshotRef": { "name": "snap-b" } },
                    "target": { "pvc": { "name": "e2e-mc-f-restored", "capacity": "1Gi" } }
                }
            })),
        )
        .await
        .expect("create Restore from namespace B's surviving Snapshot");
    wait_phase(&restores, "e2e-mc-f-restore", "Completed")
        .await
        .expect(
            "namespace B's kopia snapshot must SURVIVE namespace A's deletion and still restore",
        );

    let _ = restores
        .delete("e2e-mc-f-restore", &DeleteParams::default())
        .await;
    let _ = backups_b.delete("snap-b", &DeleteParams::default()).await;
    let _ = crepos.delete(name, &DeleteParams::default()).await;
    let nss: Api<k8s_openapi::api::core::v1::Namespace> = Api::all(client.clone());
    let _ = nss.delete(NSA, &DeleteParams::default()).await;
    let _ = nss.delete(NSB, &DeleteParams::default()).await;
}
