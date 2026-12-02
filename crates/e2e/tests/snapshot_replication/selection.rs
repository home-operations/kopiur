//! Replication selection: latest-only and mirror prune.

use super::*;

/// Selection + `latestOnly`, then a live switch to `mirrorSource` pruning.
///
/// Source holds TWO identities × two snapshots each; the replication includes
/// only ONE identity with `latestOnly: true` ⇒ exactly one copy CR (the
/// included identity's newest). Switching `spec.pruning` to `mirrorSource` and
/// deleting that source snapshot (deletionPolicy Delete, so the manifest goes)
/// converges the next runs to: the stale copy PRUNED, the new latest copied,
/// and the destination holding exactly one manifest.
///
/// Deliberately OMITTED here: the bulk-source-vanish breaker hold
/// (`PruneHeldByBreaker`) — it needs ≥ deletionProtection.threshold (10)
/// source deletions plus the ack machinery, which is wall-clock-expensive in
/// kind; the mirrorSource-deletes-classify-EXTERNAL behavior it rides on is
/// covered by the mover's pruning unit tests.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn snapshot_replication_selection_latest_only_and_mirror_prune() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_SRC: &str = "e2e-srepl-sel-src";
    const REPO_DST: &str = "e2e-srepl-sel-dst";
    const POL_KEEP: &str = "e2e-srepl-keep-pol";
    const POL_SKIP: &str = "e2e-srepl-skip-pol";
    const REPL: &str = "e2e-srepl-sel";

    ensure_repo(&client, "srepl-sel-src").await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repos,
        &cr(repository_json(
            REPO_SRC,
            "srepl-sel-src",
            serde_json::json!({}),
        )),
        "create source Repository",
    )
    .await;
    wait_phase(&repos, REPO_SRC, "Ready")
        .await
        .expect("source repository Ready");

    // Two identities over the same source PVC — two policies with pinned,
    // distinct identities (the cheapest way to get 2 identities in one repo).
    for (pol, user) in [(POL_KEEP, "sreplkeep"), (POL_SKIP, "sreplskip")] {
        create_idempotent(
            &policies,
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                pol,
                "Repository",
                REPO_SRC,
                serde_json::json!({ "identity": { "username": user, "hostname": "e2e" } }),
            )),
            "create source SnapshotPolicy",
        )
        .await;
    }
    // 2 snapshots per identity. K2 (the included identity's LATEST — created
    // second) carries deletionPolicy Delete so the mirror-prune step can really
    // remove its manifest from the source.
    let mut ids = std::collections::BTreeMap::new();
    for (name, pol, extra) in [
        ("e2e-srepl-sel-k1", POL_KEEP, serde_json::json!({})),
        (
            "e2e-srepl-sel-k2",
            POL_KEEP,
            serde_json::json!({ "deletionPolicy": "Delete" }),
        ),
        ("e2e-srepl-sel-s1", POL_SKIP, serde_json::json!({})),
        ("e2e-srepl-sel-s2", POL_SKIP, serde_json::json!({})),
    ] {
        create_idempotent(
            &backups,
            &cr(snapshot_json(E2E_NAMESPACE, name, pol, extra)),
            "create source Snapshot",
        )
        .await;
        wait_phase(&backups, name, "Succeeded")
            .await
            .expect("source Snapshot should Succeed");
        ids.insert(
            name,
            snapshot_kopia_id(&backups.get(name).await.expect("get Snapshot")),
        );
    }
    let k1_id = ids["e2e-srepl-sel-k1"].clone();
    let k2_id = ids["e2e-srepl-sel-k2"].clone();

    ensure_dest_repo(
        &client,
        REPO_DST,
        "srepl-sel-dst",
        CREDS_SECRET,
        serde_json::json!({}),
    )
    .await;

    // Include matcher for ONE identity + latestOnly ⇒ exactly one copy.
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
                "schedule": { "cron": "* * * * *" },
                "selection": {
                    "identities": { "include": [ { "username": "sreplkeep" } ] },
                    "latestOnly": true
                }
            }
        })),
        "create selective SnapshotReplication",
    )
    .await;
    let s1 = wait_last_replicated(&repls, REPL, "selective replication records a run").await;
    assert_eq!(
        s1.pointer("/lastRun/identitiesSelected")
            .and_then(|v| v.as_u64()),
        Some(1),
        "the include matcher must select exactly ONE of the two identities: {s1}"
    );

    let dest_uid = repos
        .get(REPO_DST)
        .await
        .expect("get destination Repository")
        .uid()
        .expect("uid");
    let rows = wait_until(
        "exactly one copy CR (included identity, latest only)",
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
    .expect("include+latestOnly must yield exactly one copy CR");
    let v = serde_json::to_value(&rows[0]).unwrap_or_default();
    assert_eq!(
        v.pointer("/status/snapshot/identity/username")
            .and_then(|x| x.as_str()),
        Some("sreplkeep"),
        "only the INCLUDED identity may be copied: {v}"
    );
    assert_eq!(
        copied_from_source_id(&rows[0]),
        k2_id,
        "latestOnly must copy the identity's NEWEST snapshot (k2)"
    );

    // Switch pruning to mirrorSource, then delete the copied source snapshot
    // (Delete policy ⇒ the source manifest really goes).
    repls
        .patch(
            REPL,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "pruning": { "mirrorSource": {} } } })),
        )
        .await
        .expect("patch spec.pruning to mirrorSource");
    backups
        .delete("e2e-srepl-sel-k2", &DeleteParams::default())
        .await
        .expect("delete the copied source Snapshot CR");
    wait_until(
        "the source Snapshot CR drains (finalizer deleted the source manifest)",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(backups
                .get_opt("e2e-srepl-sel-k2")
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the deletionPolicy: Delete source CR should drain, manifest included");

    // Next run(s): the stale copy (k2) is mirror-pruned — its CR deleted and,
    // via the copy's own Delete finalizer, its dest manifest too — while
    // latestOnly copies the identity's NEW latest (k1). Converge on the final
    // state; the pruned CR must be FULLY gone (finalizer released ⇒ the dest
    // manifest delete completed).
    wait_until(
        "mirrorSource converges: k2's copy pruned, k1's copy present",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            let dest_uid = dest_uid.clone();
            let k1_id = k1_id.clone();
            async move {
                let rows = copy_rows(&client, REPL, &dest_uid).await;
                let converged = rows.len() == 1
                    && copied_from_source_id(&rows[0]) == k1_id
                    && rows[0].metadata.deletion_timestamp.is_none();
                Ok(converged.then_some(()))
            }
        },
    )
    .await
    .expect("mirrorSource must prune the vanished snapshot's copy and keep mirroring the latest");

    // The destination's manifest count reflects the prune: exactly one (k1's copy).
    let count = observed_snapshot_count(&client, "e2e-srepl-sel-verify", "srepl-sel-dst").await;
    assert_eq!(
        count, 1,
        "after the mirror prune the destination must hold exactly one manifest, got {count}"
    );

    let _ = repls.delete(REPL, &DeleteParams::default()).await;
}
