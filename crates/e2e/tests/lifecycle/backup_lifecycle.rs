//! Backup → restore → delete, through a Repository and a ClusterRepository, and a
//! suspended ClusterRepository holding a backup.

use super::*;

/// A `SnapshotPolicy` whose repository ref is a `ClusterRepository` (cluster-scoped:
/// note no `namespace` on the ref — that is the whole point of this scenario).
fn cluster_backup_config_json(name: &str, crepo: &str, src_pvc: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": crepo },
            "sources": [ { "pvc": { "name": src_pvc } } ],
            // src_pvc is always a statically-provisioned (non-CSI) hostPath PVC in
            // this suite; copyMethod now defaults to Snapshot, which would fail
            // preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 }
        }
    })
}

/// The headline scenario: Repository → Snapshot (real kopia snapshot) → Restore →
/// finalizer-driven Delete. Proves the entire data path end-to-end.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn backup_restore_delete_lifecycle() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // 1. Repository becomes Ready (controller connects/creates the kopia repo).
    repos
        .create(&PostParams::default(), &cr(repository_json("e2e-repo")))
        .await
        .expect("create Repository");
    wait_phase(&repos, "e2e-repo", "Ready")
        .await
        .expect("Repository should reach Ready");

    // 2. SnapshotPolicy + Snapshot → mover Job → Succeeded with a real snapshot id.
    configs
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-cfg",
                "Repository",
                "e2e-repo",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-backup",
                "e2e-cfg",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, "e2e-backup", "Succeeded")
        .await
        .expect("Snapshot should reach Succeeded");
    let bstatus = status_json(&backups, "e2e-backup").await;
    let snap_id = bstatus
        .get("snapshot")
        .and_then(|s| s.get("kopiaSnapshotID"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !snap_id.is_empty(),
        "Snapshot status must carry a real kopia snapshot id, got {bstatus}"
    );
    // status.logTail is written by the mover at the terminal transition with the
    // documented `Snapshot created: <id>` line (it was an inert, never-written
    // field before — this guards the wiring end-to-end).
    assert_eq!(
        bstatus.get("logTail").and_then(|v| v.as_str()),
        Some(format!("Snapshot created: {snap_id}").as_str()),
        "status.logTail must carry the snapshot-created line; got {bstatus}"
    );

    // 3. Restore that Snapshot into a target PVC → Completed.
    let restore = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "e2e-restore", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-repo" },
            "source": { "snapshotRef": { "name": "e2e-backup" } },
            "target": { "pvcRef": { "name": "e2e-dst" } }
        }
    });
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create Restore");
    wait_phase(&restores, "e2e-restore", "Completed")
        .await
        .expect("Restore should reach Completed");
    // Same logTail wiring on the Restore side: the mover writes the restored
    // snapshot id at the terminal transition.
    let rstatus = status_json(&restores, "e2e-restore").await;
    assert_eq!(
        rstatus.get("logTail").and_then(|v| v.as_str()),
        Some(format!("Restore completed: snapshot {snap_id}").as_str()),
        "Restore status.logTail must carry the restored snapshot id; got {rstatus}"
    );

    // 4. Delete a Snapshot whose deletionPolicy is Delete → finalizer runs a delete
    //    Job and the CR is removed. (Use a second Snapshot so step 2's Retain one
    //    survives for inspection.)
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-backup-del",
                "e2e-cfg",
                serde_json::json!({ "deletionPolicy": "Delete" }),
            )),
        )
        .await
        .expect("create deletable Snapshot");
    wait_phase(&backups, "e2e-backup-del", "Succeeded")
        .await
        .expect("deletable Snapshot should reach Succeeded");
    backups
        .delete("e2e-backup-del", &DeleteParams::default())
        .await
        .expect("delete Snapshot");
    wait_until(
        "e2e-backup-del removed after finalizer",
        default_timeout(),
        poll_interval(),
        || async {
            match backups.get_opt("e2e-backup-del").await? {
                Some(_) => Ok(None),
                None => Ok(Some(())),
            }
        },
    )
    .await
    .expect("Snapshot CR should be removed once the snapshot-cleanup finalizer runs");
}

/// Regression guard (the "ClusterRepository references are ignored" bug): a
/// `SnapshotPolicy` that references a cluster-scoped `ClusterRepository` must drive
/// a Snapshot all the way to `Succeeded`. Before the fix, the controller resolved
/// every repository ref as a namespaced `Repository` regardless of `kind`, so a
/// `kind: ClusterRepository` config failed with
/// `missing dependency: Repository <ns>/<name>` and never produced a snapshot —
/// this test would time out at `wait_phase(... "Succeeded")`.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn cluster_repository_backup_lifecycle() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // 1. ClusterRepository becomes Ready (cluster-scoped; controller watches it
    //    cluster-wide under the e2e ClusterRole).
    crepos
        .create(
            &PostParams::default(),
            &cr(cluster_repository_json("e2e-crepo")),
        )
        .await
        .expect("create ClusterRepository");
    wait_phase(&crepos, "e2e-crepo", "Ready")
        .await
        .expect("ClusterRepository should reach Ready");

    // 2. A SnapshotPolicy referencing it by `kind: ClusterRepository` (no namespace
    //    on the ref) + a Snapshot → mover Job → Succeeded with a real snapshot id.
    configs
        .create(
            &PostParams::default(),
            &cr(cluster_backup_config_json(
                "e2e-cfg-crepo",
                "e2e-crepo",
                "e2e-src",
            )),
        )
        .await
        .expect("create SnapshotPolicy (ClusterRepository-backed)");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-backup-crepo",
                "e2e-cfg-crepo",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, "e2e-backup-crepo", "Succeeded")
        .await
        .expect("ClusterRepository-backed Snapshot should reach Succeeded");
    let bstatus = status_json(&backups, "e2e-backup-crepo").await;
    let snap_id = bstatus
        .get("snapshot")
        .and_then(|s| s.get("kopiaSnapshotID"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !snap_id.is_empty(),
        "ClusterRepository-backed Snapshot must carry a real kopia snapshot id, got {bstatus}"
    );

    // Cleanup the cluster-scoped resource (the namespaced ones GC with the ns).
    let _ = crepos.delete("e2e-crepo", &DeleteParams::default()).await;
}

/// The `Ready` condition's `reason`, if any.
fn ready_reason(status: &serde_json::Value) -> Option<String> {
    status
        .get("conditions")
        .and_then(|c| c.as_array())?
        .iter()
        .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("Ready"))
        .and_then(|c| c.get("reason").and_then(|s| s.as_str()))
        .map(str::to_string)
}

/// Regression guard for #689: while a `ClusterRepository` is `suspend: true`,
/// a Snapshot against it must NOT run. It must park `Pending` with reason
/// `RepositorySuspended`, and complete on its own once the repository is
/// unsuspended. Before the fix the Snapshot gate read only `status.phase`
/// (which suspend leaves at `Ready`), so the backup ran straight to
/// `Succeeded` while the repository was suspended — this test would fail at
/// the "still Pending" assertion.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn suspended_cluster_repository_holds_a_backup_until_unsuspended() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pp = PatchParams::default();

    // 1. A healthy ClusterRepository, then suspended. Wait until the repository
    //    reconcile has observed the suspend (its own Ready reason flips), so the
    //    Snapshot below meets a suspended, still-`phase: Ready` repository —
    //    exactly the reported shape.
    crepos
        .create(
            &PostParams::default(),
            &cr(cluster_repository_json("e2e-crepo-susp")),
        )
        .await
        .expect("create ClusterRepository");
    wait_phase(&crepos, "e2e-crepo-susp", "Ready")
        .await
        .expect("ClusterRepository should reach Ready");
    crepos
        .patch(
            "e2e-crepo-susp",
            &pp,
            &Patch::Merge(serde_json::json!({ "spec": { "suspend": true } })),
        )
        .await
        .expect("suspend the ClusterRepository");
    wait_until(
        "ClusterRepository Ready reason = Suspended",
        default_timeout(),
        poll_interval(),
        || async {
            let st = status_json(&crepos, "e2e-crepo-susp").await;
            Ok((ready_reason(&st).as_deref() == Some("Suspended")).then_some(()))
        },
    )
    .await
    .expect("the suspend should be observed by the repository reconcile");

    // 2. A Snapshot against it parks Pending/RepositorySuspended — no run.
    configs
        .create(
            &PostParams::default(),
            &cr(cluster_backup_config_json(
                "e2e-cfg-crepo-susp",
                "e2e-crepo-susp",
                "e2e-src",
            )),
        )
        .await
        .expect("create SnapshotPolicy (suspended ClusterRepository)");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-backup-crepo-susp",
                "e2e-cfg-crepo-susp",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");
    wait_until(
        "Snapshot parked Pending with reason RepositorySuspended",
        default_timeout(),
        poll_interval(),
        || async {
            let st = status_json(&backups, "e2e-backup-crepo-susp").await;
            let pending = st.get("phase").and_then(|p| p.as_str()) == Some("Pending");
            let held = ready_reason(&st).as_deref() == Some("RepositorySuspended");
            Ok((pending && held).then_some(()))
        },
    )
    .await
    .expect("a Snapshot against a suspended ClusterRepository must park, not run");
    // Give a (buggy) controller ample time to launch anyway: still parked.
    tokio::time::sleep(Duration::from_secs(20)).await;
    let st = status_json(&backups, "e2e-backup-crepo-susp").await;
    assert_eq!(
        st.get("phase").and_then(|p| p.as_str()),
        Some("Pending"),
        "the backup must still be held while the repository is suspended, got {st}"
    );
    assert!(
        st.get("snapshot").is_none(),
        "no kopia snapshot may be written while suspended, got {st}"
    );

    // 3. Unsuspend: the held backup resumes on its own and succeeds.
    crepos
        .patch(
            "e2e-crepo-susp",
            &pp,
            &Patch::Merge(serde_json::json!({ "spec": { "suspend": false } })),
        )
        .await
        .expect("unsuspend the ClusterRepository");
    wait_phase(&backups, "e2e-backup-crepo-susp", "Succeeded")
        .await
        .expect("the held Snapshot should complete once the repository is unsuspended");
    let st = status_json(&backups, "e2e-backup-crepo-susp").await;
    let snap_id = st
        .get("snapshot")
        .and_then(|s| s.get("kopiaSnapshotID"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(!snap_id.is_empty(), "a real kopia snapshot id, got {st}");

    let _ = backups
        .delete("e2e-backup-crepo-susp", &DeleteParams::default())
        .await;
    let _ = crepos
        .delete("e2e-crepo-susp", &DeleteParams::default())
        .await;
}
