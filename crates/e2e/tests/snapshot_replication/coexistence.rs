//! Replicated history coexists with direct backups at the destination.

use super::*;

/// A policy's config-labeled (directly-produced) `Snapshot` CRs.
async fn config_labeled(client: &Client, policy: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    api.list(&ListParams::default().labels(&format!("{CONFIG_LABEL}={policy}")))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// Coexistence (the #368 consolidation claim): a destination that is ALSO a
/// live direct-backup target. Both directions must hold:
/// - the direct policy's GFS retention (`keepLatest: 1`, Delete) prunes ONLY
///   its own config-labeled rows — the replicated copy CR and its manifest
///   survive untouched;
/// - the replication's copy set never absorbs the direct rows (label
///   conjunction: copies carry `SNAPSHOT_REPLICATION_LABEL`, direct rows carry
///   `CONFIG_LABEL`, and their kopia ids are disjoint).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn snapshot_replication_coexists_with_direct_backups_at_destination() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_SRC: &str = "e2e-srepl-coex-src";
    const SPOL: &str = "e2e-srepl-coex-spol";
    const SB1: &str = "e2e-srepl-coex-sb1";
    const REPO_DST: &str = "e2e-srepl-coex-dst";
    const DPOL: &str = "e2e-srepl-coex-dpol";
    const D1: &str = "e2e-srepl-coex-d1";
    const D2: &str = "e2e-srepl-coex-d2";
    const REPL: &str = "e2e-srepl-coex";

    // Source with one snapshot; destination on the SHARED password (the
    // different-password contract is scenario 1's job).
    ensure_seed(&client, REPO_SRC, SPOL, SB1, "srepl-coex-src").await;
    ensure_dest_repo(
        &client,
        REPO_DST,
        "srepl-coex-dst",
        CREDS_SECRET,
        serde_json::json!({}),
    )
    .await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups_src_id = snapshot_kopia_id(&backups.get(SB1).await.expect("get source Snapshot"));

    // The destination's OWN direct policy: distinct identity, tight GFS
    // (keepLatest: 1) with Delete so the prune really removes kopia data.
    create_idempotent(
        &policies,
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            DPOL,
            "Repository",
            REPO_DST,
            serde_json::json!({
                "identity": { "username": "coexdirect", "hostname": "e2e" },
                "defaultDeletionPolicy": "Delete",
                "retention": { "keepLatest": 1 }
            }),
        )),
        "create direct SnapshotPolicy at the destination",
    )
    .await;
    create_idempotent(
        &backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            D1,
            DPOL,
            serde_json::json!({ "deletionPolicy": "Delete" }),
        )),
        "create first direct backup",
    )
    .await;
    wait_phase(&backups, D1, "Succeeded")
        .await
        .expect("first direct backup should Succeed");
    let d1_id = snapshot_kopia_id(&backups.get(D1).await.expect("get D1"));

    // The replication (full history, pruning none). The webhook WARNS about the
    // dest-side policy overlap (match-all selection) but admits — mirrorSource
    // is the only denied combination.
    let repls: Api<SnapshotReplication> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repls,
        &cr(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotReplication",
            "metadata": { "name": REPL, "namespace": E2E_NAMESPACE },
            "spec": {
                "sourceRef": { "kind": "Repository", "name": REPO_SRC },
                "destinationRef": { "kind": "Repository", "name": REPO_DST },
                "schedule": { "cron": "* * * * *" }
            }
        })),
        "create SnapshotReplication",
    )
    .await;
    wait_last_replicated(&repls, REPL, "coexistence replication records a run").await;
    wait_ready(&repls, REPL)
        .await
        .expect("the coexistence replication must heal Ready=True");

    let dest_uid = repos
        .get(REPO_DST)
        .await
        .expect("get destination Repository")
        .uid()
        .expect("uid");
    let copies = wait_until(
        "the source snapshot materializes as one copy CR",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            let dest_uid = dest_uid.clone();
            async move {
                let rows = copy_rows(&client, REPL, &dest_uid).await;
                Ok((rows.len() == 1).then_some(rows))
            }
        },
    )
    .await
    .expect("exactly one copy CR for the single source snapshot");
    let copy_uid = copies[0].uid().expect("copy CR uid");
    let copy_kopia_id = snapshot_kopia_id(&copies[0]);
    assert_eq!(
        copied_from_source_id(&copies[0]),
        backups_src_id,
        "the copy's lineage must point at the source manifest"
    );

    // Second direct backup → GFS (keepLatest: 1) prunes D1: CR deleted AND its
    // kopia manifest removed (Delete + operator prune, breaker-exempt).
    create_idempotent(
        &backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            D2,
            DPOL,
            serde_json::json!({ "deletionPolicy": "Delete" }),
        )),
        "create second direct backup",
    )
    .await;
    wait_phase(&backups, D2, "Succeeded")
        .await
        .expect("second direct backup should Succeed");
    let d2_id = snapshot_kopia_id(&backups.get(D2).await.expect("get D2"));
    wait_until(
        "GFS converges the direct rows to exactly the newest (D1 fully drained)",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                let rows = config_labeled(&client, DPOL).await;
                let converged = rows.len() == 1
                    && rows[0].name_any() == D2
                    && rows[0].metadata.deletion_timestamp.is_none();
                Ok(converged.then_some(()))
            }
        },
    )
    .await
    .expect("keepLatest: 1 must prune the older direct row (and ONLY direct rows)");

    // Direction 1: the replicated copy survived the direct prune, untouched.
    let copies_after = copy_rows(&client, REPL, &dest_uid).await;
    assert_eq!(
        copies_after.len(),
        1,
        "the copy CR set must be untouched by direct GFS"
    );
    assert_eq!(
        copies_after[0].uid(),
        Some(copy_uid.clone()),
        "the SAME copy CR must survive (not a delete/recreate)"
    );
    let v = serde_json::to_value(&copies_after[0]).unwrap_or_default();
    assert_eq!(
        v.pointer("/status/phase").and_then(|x| x.as_str()),
        Some("Succeeded"),
        "{v}"
    );

    // Direction 2: the copy set never absorbs direct rows — disjoint labels AND
    // disjoint kopia ids.
    assert!(
        copies_after[0].labels().get(CONFIG_LABEL).is_none(),
        "a copy CR must never carry a policy config label"
    );
    assert!(
        copy_kopia_id != d1_id && copy_kopia_id != d2_id,
        "the copy's manifest must be distinct from every direct manifest"
    );
    let d2_row = backups.get(D2).await.expect("get D2");
    assert!(
        d2_row.labels().get(SNAPSHOT_REPLICATION_LABEL).is_none(),
        "a direct row must never carry the replication label"
    );

    // kopia-side proof for both directions at once: the destination holds
    // exactly the surviving direct manifest + the replicated copy. (D1's
    // manifest really pruned; the copy's manifest really intact.)
    let count = observed_snapshot_count(&client, "e2e-srepl-coex-verify", "srepl-coex-dst").await;
    assert_eq!(
        count, 2,
        "destination must hold exactly (1 direct kept + 1 replicated copy), got {count}"
    );

    let _ = repls.delete(REPL, &DeleteParams::default()).await;
}
