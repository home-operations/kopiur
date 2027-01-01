//! Copies that vanish from the destination behind Kopiur's back (#935).

use super::*;

use kopiur_api::consts::RUN_REQUESTED_ANNOTATION;

/// kopia's "no effective limit" for a `keep-*` count, as the mover pins it.
const KEEP_MAX: i64 = 2_147_483_647;

const DST_SUBPATH: &str = "srepl-stale-dst";
const REPL: &str = "e2e-srepl-stale";

/// `(snapshot name, kopia id, start time)` of a copy CR.
fn copy_facts(row: &Snapshot) -> (String, String, String) {
    let v = serde_json::to_value(row).unwrap_or_default();
    let start = v
        .pointer("/status/timing/startTime")
        .and_then(|t| t.as_str())
        .unwrap_or_else(|| panic!("copy {} records its start time: {v}", row.name_any()));
    (row.name_any(), snapshot_kopia_id(row), start.to_string())
}

/// This replication's copy CRs once exactly `n` of them record a kopia id.
async fn wait_copies(client: &Client, dest_uid: &str, n: usize, what: &str) -> Vec<Snapshot> {
    wait_until(what, default_timeout(), poll_interval(), || async {
        let rows = copy_rows(client, REPL, dest_uid).await;
        let settled = rows.len() == n && rows.iter().all(|r| !snapshot_kopia_id(r).is_empty());
        Ok(settled.then_some(rows))
    })
    .await
    .unwrap_or_else(|e| panic!("{what}: {e}"))
}

/// Request a run and return the status it stamped. The schedule is yearly, so
/// nothing else can move `lastReplicated`.
async fn run_again(repls: &Api<SnapshotReplication>, last: &str) -> serde_json::Value {
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repls
        .patch(
            REPL,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "metadata": { "annotations": { RUN_REQUESTED_ANNOTATION: at } }
            })),
        )
        .await
        .expect("request a second replication run");
    wait_until(
        "the requested run stamps a new status.lastReplicated",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(repls, REPL).await;
            let moved = s
                .get("lastReplicated")
                .and_then(|v| v.as_str())
                .is_some_and(|t| !t.is_empty() && t != last);
            Ok(moved.then_some(s))
        },
    )
    .await
    .expect("the requested run should succeed")
}

/// The destination's own kopia retention must be off for a copied identity:
/// `kopia snapshot migrate` applies it while copying and deletes copies outside
/// it.
async fn assert_retention_pinned(client: &Client, identity: &serde_json::Value) {
    let policies = json_array(
        &raw_kopia(
            client,
            "e2e-srepl-stale-policies",
            DST_SUBPATH,
            &["policy", "list", "--json"],
        )
        .await,
    );
    let pinned = policies
        .iter()
        .find(|p| {
            p["target"]["userName"] == identity["username"]
                && p["target"]["host"] == identity["hostname"]
                && p["target"]["path"] == identity["sourcePath"]
        })
        .unwrap_or_else(|| panic!("no policy at the path of {identity}: {policies:#?}"));
    for keep in [
        "keepLatest",
        "keepHourly",
        "keepDaily",
        "keepWeekly",
        "keepMonthly",
        "keepAnnual",
    ] {
        assert_eq!(pinned["retention"][keep], KEEP_MAX, "{keep} in {pinned}");
    }
}

/// #935, end to end. The first run pins the destination's kopia retention. Then
/// a copy is deleted from the destination with kopia itself, which is what the
/// unpinned retention did, and the next run has to repair it:
///
/// - the snapshot is copied again, under a new kopia id and a new CR;
/// - the old CR, which claims a snapshot that is gone, is removed;
/// - removing it leaves the new copy alone. The two describe the same snapshot
///   (same identity, same start time), and the finalizer's stale-id self-heal
///   used to take one for the other and delete it.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn snapshot_replication_repairs_a_copy_deleted_from_the_destination() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_SRC: &str = "e2e-srepl-stale-src";
    const REPO_DST: &str = "e2e-srepl-stale-dst";
    const POLICY: &str = "e2e-srepl-stale-policy";

    // 1. Two source snapshots, an empty destination.
    ensure_seed(
        &client,
        REPO_SRC,
        POLICY,
        "e2e-srepl-stale-b1",
        "srepl-stale-src",
    )
    .await;
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            "e2e-srepl-stale-b2",
            POLICY,
            serde_json::json!({}),
        )),
        "create the second source Snapshot",
    )
    .await;
    wait_phase(&backups, "e2e-srepl-stale-b2", "Succeeded")
        .await
        .expect("the second source Snapshot should succeed");
    ensure_dest_repo(
        &client,
        REPO_DST,
        DST_SUBPATH,
        CREDS_SECRET,
        serde_json::json!({}),
    )
    .await;

    // 2. Full history, and a retention wide enough to keep both copies, so that
    //    every disappearance below has another cause.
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
                // Yearly: one catch-up run now, then only requested runs.
                "schedule": { "cron": "0 5 1 1 *" },
                "pruning": { "retention": { "keepLatest": 10 } }
            }
        })),
        "create SnapshotReplication",
    )
    .await;
    let first = wait_last_replicated(&repls, REPL, "the first run succeeds").await;

    let dest_uid = Api::<Repository>::namespaced(client.clone(), E2E_NAMESPACE)
        .get(REPO_DST)
        .await
        .expect("get destination Repository")
        .uid()
        .expect("destination Repository has a uid");
    let before = wait_copies(&client, &dest_uid, 2, "both snapshots are copied").await;

    // 3. The pin.
    let identity = serde_json::to_value(&before[0])
        .unwrap_or_default()
        .pointer("/status/snapshot/identity")
        .cloned()
        .expect("a copy records its identity");
    assert_retention_pinned(&client, &identity).await;

    // 4. Lose one copy behind Kopiur's back. Its CR stays.
    let (lost_name, lost_id, lost_start) = copy_facts(&before[0]);
    raw_kopia(
        &client,
        "e2e-srepl-stale-delete",
        DST_SUBPATH,
        &["snapshot", "delete", &lost_id, "--delete"],
    )
    .await;
    let after_loss =
        manifest_ids(&raw_snapshots(&client, "e2e-srepl-stale-lost", DST_SUBPATH).await);
    assert_eq!(
        after_loss,
        BTreeSet::from([snapshot_kopia_id(&before[1])]),
        "only the other copy is left"
    );

    // 5. The next run copies it again and drops the stale CR.
    let last = first["lastReplicated"].as_str().unwrap_or_default();
    let second = run_again(&repls, last).await;
    let run = &second["lastRun"];
    for (counter, want) in [
        ("snapshotsCopied", 1),
        ("alreadyPresent", 1),
        ("failed", 0),
        ("staleCopiesRemoved", 1),
        ("pruned", 0),
    ] {
        assert_eq!(run[counter], want, "lastRun.{counter}: {second}");
    }
    wait_until(
        "the stale copy CR and its finalizer are gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(backups.get_opt(&lost_name).await?.is_none().then_some(())) },
    )
    .await
    .expect("the CR of the deleted copy must be removed");

    let after = wait_copies(&client, &dest_uid, 2, "the lost snapshot has a new copy CR").await;
    let recopied = after
        .iter()
        .map(copy_facts)
        .find(|(_, _, start)| *start == lost_start)
        .unwrap_or_else(|| panic!("no copy CR for the snapshot started at {lost_start}"));
    assert_ne!(recopied.0, lost_name, "a new CR");
    assert_ne!(recopied.1, lost_id, "with a new kopia id");

    // 6. Read AFTER the stale CR's finalizer released: whatever deleting that CR
    //    did to the repository has happened by now.
    let held = manifest_ids(&raw_snapshots(&client, "e2e-srepl-stale-kept", DST_SUBPATH).await);
    let recorded: BTreeSet<String> = after.iter().map(snapshot_kopia_id).collect();
    assert_eq!(
        held, recorded,
        "the destination must hold exactly the snapshots its copy CRs record; removing the \
         stale CR must not delete the new copy ({})",
        recopied.1
    );

    let _ = repls.delete(REPL, &DeleteParams::default()).await;
}
