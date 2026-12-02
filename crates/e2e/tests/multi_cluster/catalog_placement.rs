//! Catalog placement across clusters: own cluster-qualified snapshots place in
//! their namespace, foreign ones are ignored and counted, legacy bare hostnames
//! still place.

use super::*;

/// This repository CR's discovered rows across EVERY namespace — used to
/// assert a foreign-ignored snapshot materialized NOWHERE at all (scenario b).
async fn discovered_rows_any_ns(client: &Client, repo_uid: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::all(client.clone());
    let selector = format!(
        "kopiur.home-operations.com/origin=discovered,\
         kopiur.home-operations.com/repository-uid={repo_uid}"
    );
    api.list(&ListParams::default().labels(&selector))
        .await
        .expect("list discovered Snapshots (cluster-wide)")
        .items
}

/// A discovered row's recorded kopia identity hostname.
fn row_hostname(s: &Snapshot) -> String {
    let v = serde_json::to_value(s).unwrap_or_default();
    v.pointer("/status/snapshot/identity/hostname")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// (a) A `ClusterRepository` with `identityDefaults.cluster: east`: a snapshot
/// seeded by a foreign writer under the CLUSTER-QUALIFIED hostname convention
/// this cluster itself would produce (`<ns>.east`) — simulating aged-out/DR
/// history (kopia data survives; no `Snapshot` CR was ever created for it in
/// THIS cluster) — must still materialize as a discovered row IN that
/// namespace, and a live `SnapshotPolicy` referencing the same repository
/// must resolve THAT SAME cluster-qualified hostname as its default identity.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cluster_qualified_own_snapshots_place_in_their_namespace() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::WorkloadNs])
        .await
        .expect("provision MinIO + workload namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), consts::WORKLOAD_NS);

    let name = "e2e-mc-a";
    let bucket = "kopiur-mc-a";
    let hostname = format!("{}.east", consts::WORKLOAD_NS);

    crepos
        .create(
            &PostParams::default(),
            &cr(crepo_json(
                name,
                bucket,
                "east",
                serde_json::json!({ "list": [consts::WORKLOAD_NS] }),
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

    // Simulate aged-out/DR history: a foreign writer connects OUT-OF-BAND and
    // snapshots under this cluster's OWN qualified hostname convention — no
    // Snapshot CR was ever created for it here. NO WipeBucket / CreateRepo here:
    // kopiur (create: true, above) already created the repository in this
    // bucket — wiping it or re-`create`ing over it would destroy/conflict with
    // that repository, so the seeder only CONNECTS to what already exists.
    run_seeder(
        &client,
        "e2e-mc-a-seed",
        &[
            SeedStep::WriteFile {
                dir: "app",
                file: "f.txt",
                content: "aged-out-dr-history",
            },
            SeedStep::ConnectRepo {
                bucket,
                username: "legacy",
                hostname: &hostname,
            },
            SeedStep::Snapshot { dir: "app" },
        ],
    )
    .await;

    // Spec-change bump: deterministic, immediate rescan (see module docs).
    bump_catalog(&crepos, name, 3650).await;
    wait_discovered_count(&crepos, name, 1).await;

    let repo_uid = crepos
        .get(name)
        .await
        .expect("get ClusterRepository")
        .uid()
        .expect("uid");
    let rows = discovered_rows(&client, consts::WORKLOAD_NS, &repo_uid)
        .await
        .expect("list discovered Snapshots");
    assert_eq!(
        rows.len(),
        1,
        "the cluster-qualified snapshot should land in its own namespace"
    );
    let v = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(
        v.pointer("/spec/deletionPolicy").and_then(|x| x.as_str()),
        Some("Retain"),
        "discovered rows are FORCED Retain: {v}"
    );
    assert_eq!(
        row_hostname(&rows[0]),
        hostname,
        "the discovered row's identity hostname must be the cluster-qualified one: {v}"
    );

    // A live SnapshotPolicy (no identity override) resolves the SAME default.
    policies
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "SnapshotPolicy",
                "metadata": { "name": "e2e-mc-a-policy", "namespace": consts::WORKLOAD_NS },
                "spec": {
                    "repository": { "kind": "ClusterRepository", "name": name },
                    "sources": [ { "pvc": { "name": consts::PVC_SRC } } ],
                    "copyMethod": "Direct"
                }
            })),
        )
        .await
        .expect("create SnapshotPolicy");
    wait_until(
        "policy resolves the cluster-qualified default hostname",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&policies, "e2e-mc-a-policy").await;
            let h = s
                .pointer("/resolved/identity/hostname")
                .and_then(|v| v.as_str());
            Ok((h == Some(hostname.as_str())).then_some(()))
        },
    )
    .await
    .expect("SnapshotPolicy.status.resolved.identity.hostname should be `<ns>.east`");

    let _ = policies
        .delete("e2e-mc-a-policy", &DeleteParams::default())
        .await;
    let _ = crepos.delete(name, &DeleteParams::default()).await;
}

/// (b) A snapshot seeded under ANOTHER cluster's qualified hostname
/// (`<ns>.west`, this repository being `east`) must be ignored entirely: no
/// discovered `Snapshot` CR anywhere, `status.catalog.foreignSnapshotCount`
/// counts it, and — critically — NO `DiscoveredSnapshotUnplaced` Warning event
/// is published for the repository (pre-M4 code warned here; a foreign
/// snapshot on a repository shared across clusters is expected and routine,
/// not a misconfiguration).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn foreign_cluster_snapshots_are_ignored_and_counted() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::WorkloadNs])
        .await
        .expect("provision MinIO + workload namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());

    let name = "e2e-mc-b";
    let bucket = "kopiur-mc-b";
    let hostname = format!("{}.west", consts::WORKLOAD_NS);

    crepos
        .create(
            &PostParams::default(),
            &cr(crepo_json(
                name,
                bucket,
                "east",
                serde_json::json!({ "list": [consts::WORKLOAD_NS] }),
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

    // NO WipeBucket / CreateRepo: kopiur (create: true, above) already created
    // the repository here — the seeder only CONNECTS to it.
    run_seeder(
        &client,
        "e2e-mc-b-seed",
        &[
            SeedStep::WriteFile {
                dir: "app",
                file: "f.txt",
                content: "another-clusters-data",
            },
            SeedStep::ConnectRepo {
                bucket,
                username: "peer",
                hostname: &hostname,
            },
            SeedStep::Snapshot { dir: "app" },
        ],
    )
    .await;

    bump_catalog(&crepos, name, 3650).await;
    wait_until(
        "foreign snapshot counted, never discovered",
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
    .expect("a foreign-cluster snapshot must be counted, never discovered");

    let repo_uid = crepos
        .get(name)
        .await
        .expect("get ClusterRepository")
        .uid()
        .expect("uid");
    let rows = discovered_rows_any_ns(&client, &repo_uid).await;
    assert!(
        rows.is_empty(),
        "a foreign-cluster snapshot must materialize NOWHERE: {rows:?}"
    );

    // Cluster-scoped objects publish Events into the "default" namespace (see
    // `kube::runtime::events::Recorder::new`'s doc: "Cluster scoped objects
    // will publish events in the default namespace").
    let events: Api<Event> = Api::namespaced(client.clone(), "default");
    let list = events
        .list(&ListParams::default())
        .await
        .expect("list events in the default namespace");
    let unplaced: Vec<&Event> = list
        .items
        .iter()
        .filter(|e| {
            e.reason.as_deref() == Some("DiscoveredSnapshotUnplaced")
                && e.regarding
                    .as_ref()
                    .is_some_and(|r| r.name.as_deref() == Some(name))
        })
        .collect();
    assert!(
        unplaced.is_empty(),
        "a foreign-cluster snapshot is EXPECTED and routine, never a Warning: {unplaced:?}"
    );

    let _ = crepos.delete(name, &DeleteParams::default()).await;
}

/// (c) A bare hostname (no `.<cluster>` suffix at all — written before cluster
/// identity existed, or by a bare-hostname legacy writer) still places
/// normally under cluster mode, as long as the namespace it names is allowed
/// (the home-cluster legacy rule: [`kopiur_api::identity::HostClass::Bare`]
/// with `ns_allowed` places exactly like [`kopiur_api::identity::HostClass::OwnCluster`]).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn legacy_bare_hostnames_still_place() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::WorkloadNs])
        .await
        .expect("provision MinIO + workload namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());

    let name = "e2e-mc-c";
    let bucket = "kopiur-mc-c";

    crepos
        .create(
            &PostParams::default(),
            &cr(crepo_json(
                name,
                bucket,
                "east",
                serde_json::json!({ "list": [consts::WORKLOAD_NS] }),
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

    // NO WipeBucket / CreateRepo: kopiur (create: true, above) already created
    // the repository here — the seeder only CONNECTS to it.
    run_seeder(
        &client,
        "e2e-mc-c-seed",
        &[
            SeedStep::WriteFile {
                dir: "app",
                file: "f.txt",
                content: "pre-cluster-identity-history",
            },
            // A BARE hostname (== the namespace, no `.east` suffix): legacy,
            // written before this repository ever had a cluster identity.
            SeedStep::ConnectRepo {
                bucket,
                username: "legacy",
                hostname: consts::WORKLOAD_NS,
            },
            SeedStep::Snapshot { dir: "app" },
        ],
    )
    .await;

    bump_catalog(&crepos, name, 3650).await;
    wait_discovered_count(&crepos, name, 1).await;

    let repo_uid = crepos
        .get(name)
        .await
        .expect("get ClusterRepository")
        .uid()
        .expect("uid");
    let rows = discovered_rows(&client, consts::WORKLOAD_NS, &repo_uid)
        .await
        .expect("list discovered Snapshots");
    assert_eq!(
        rows.len(),
        1,
        "the bare-hostname legacy row should still place"
    );
    assert_eq!(
        row_hostname(&rows[0]),
        consts::WORKLOAD_NS,
        "the bare hostname is preserved verbatim (never rewritten to `<ns>.east`)"
    );

    let _ = crepos.delete(name, &DeleteParams::default()).await;
}
