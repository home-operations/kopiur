//! The shape and limits of `snapdel` batch Jobs: the concurrency throttle and the
//! persistent repository cache mount.

use super::*;
/// Env knob capping concurrent batch-delete Jobs (`crate::config::MAX_CONCURRENT_DELETE_JOBS_ENV`).
const MAX_CONCURRENT_DELETE_JOBS_ENV: &str = "KOPIUR_MAX_CONCURRENT_DELETE_JOBS";

/// Patch the operator controller Deployment's `KOPIUR_MAX_CONCURRENT_DELETE_JOBS`
/// env to `value` (strategic-merge on the container by name, updating the env entry
/// that the chart always renders) and wait for the rollout to complete, so the ONLY
/// running controller pod is the one carrying the new value. `"0"` restores the
/// chart default (uncapped). Mirrors `leader_election::scale_controller`'s
/// Deployment-mutation style.
async fn set_delete_job_cap(client: &Client, value: &str) -> anyhow::Result<()> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    api.patch(
        CONTROLLER_DEPLOYMENT,
        &PatchParams::default(),
        &Patch::Strategic(serde_json::json!({
            "spec": { "template": { "spec": { "containers": [
                { "name": CONTROLLER_CONTAINER,
                  "env": [ { "name": MAX_CONCURRENT_DELETE_JOBS_ENV, "value": value } ] }
            ]}}}
        })),
    )
    .await?;
    wait::deployment_ready(client, E2E_NAMESPACE, CONTROLLER_DEPLOYMENT).await
}

// --- Scenario 7: the concurrency throttle caps live batch Jobs -----------------

const THROTTLE_SUBPATH: &str = "massdel-throttle";

/// With `KOPIUR_MAX_CONCURRENT_DELETE_JOBS=1` on the operator Deployment, at most ONE
/// live batch delete Job may exist cluster-wide at any instant — a second wave is
/// throttled until the first goes terminal. Same shape as scenario 6 (3 then 2), but
/// the load-bearing, timing-robust assertion is the INVARIANT (never two live at
/// once), enforced by the cap regardless of how fast a batch runs; both waves still
/// drain and delete their kopia snapshots.
///
/// Deployment mutation is done the `scale_controller` way (patch + rollout wait) and
/// RESTORED (env back to `0` = uncapped + rollout wait) on EVERY exit, so no other
/// binary in the same `--test-threads=1` run inherits the cap. The mutation window is
/// entered only AFTER seeding (which uses panicking helpers); everything inside it
/// `?`-propagates, so a failure never skips the restore. Returns `Result` for that.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn throttle_caps_concurrent_batch_jobs() -> anyhow::Result<()> {
    let Some(world) = World::connect().await else {
        return Ok(());
    };
    world.ensure(&[Need::Filesystem]).await?;
    let client: Client = world.client().clone();
    ensure_repo(&client, THROTTLE_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-massdel-throttle-repo";
    const POLICY: &str = "e2e-massdel-throttle-pol";
    const NAMES: [&str; 5] = [
        "e2e-massdel-thr-1",
        "e2e-massdel-thr-2",
        "e2e-massdel-thr-3",
        "e2e-massdel-thr-4",
        "e2e-massdel-thr-5",
    ];

    // Setup + seed while UNCAPPED (panicking helpers fine — no env mutation yet).
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                THROTTLE_SUBPATH,
                serde_json::json!({ "maintenance": { "enabled": false } }),
            )),
        )
        .await
        .expect("create Repository");
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("Repository should reach Ready");
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({ "retention": { "keepLatest": 20 } }),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    seed_manual_snapshots(&backups, POLICY, &NAMES).await;
    let a_names = &NAMES[..3];
    let b_names = &NAMES[3..];
    let mut set_a: BTreeSet<String> = BTreeSet::new();
    for n in a_names {
        set_a.insert(snapshot_uid(&backups, n).await);
    }
    let mut set_b: BTreeSet<String> = BTreeSet::new();
    for n in b_names {
        set_b.insert(snapshot_uid(&backups, n).await);
    }
    let mine: BTreeSet<String> = set_a.union(&set_b).cloned().collect();
    let kopia_before =
        observed_snapshot_count(&client, "e2e-massdel-throttle-verify-1", THROTTLE_SUBPATH).await;
    assert_eq!(
        kopia_before, 5,
        "five snapshots must exist before, got {kopia_before}"
    );

    // Enter the mutation window: cap concurrent batch delete Jobs to 1. Guard the
    // SET too: if the env patch applied but the rollout wait then errored, the env is
    // already "1", so the restore below MUST still run — don't `?`-return here.
    let set_result = set_delete_job_cap(&client, "1").await;

    // Everything inside `?`-propagates so a failure still hits the restore below.
    let body: anyhow::Result<()> = async {
        // If the cap could not be set, exercise nothing under it (restore still runs).
        if set_result.is_err() {
            return Ok(());
        }
        // Wave 1: delete 3, wait for its batch Job to fire.
        delete_snapshots_and_settle(&backups, a_names).await?;
        find_batch_with_members(&jobs, &set_a).await?;
        // Wave 2: delete the other 2 (would fire concurrently if uncapped).
        delete_snapshots_and_settle(&backups, b_names).await?;

        // Drive the drain, asserting the INVARIANT on every poll: at most one LIVE
        // batch Job for this repo at any instant. Poll fast (1s) so a real >1 window
        // (which would persist for a whole batch's lifetime) cannot slip through.
        let mut saw_a = false;
        let mut saw_b = false;
        let deadline = Instant::now() + Duration::from_secs(360);
        loop {
            let js = my_batch_jobs(&jobs, &mine).await;
            let live = js
                .iter()
                .filter(|j| batch_job_state(j) == BatchJobState::Live)
                .count();
            anyhow::ensure!(
                live <= 1,
                "throttle cap=1 violated: {live} live batch Jobs for one repo simultaneously"
            );
            for j in &js {
                let m = batch_members(j);
                if m == set_a {
                    saw_a = true;
                }
                if m == set_b {
                    saw_b = true;
                }
            }
            let mut remaining = 0usize;
            for n in NAMES {
                if backups.get_opt(n).await?.is_some() {
                    remaining += 1;
                }
            }
            if remaining == 0 {
                break;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "throttled waves did not all drain within the deadline"
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        anyhow::ensure!(saw_a, "wave-1 batch Job (setA) was never observed");
        anyhow::ensure!(saw_b, "wave-2 batch Job (setB) was never observed");
        Ok(())
    }
    .await;

    // ALWAYS restore the cap to uncapped (chart default `0`) + rollout wait.
    let restore = set_delete_job_cap(&client, "0").await;
    // Best-effort cleanup regardless of outcome.
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
    // Propagate the cap-set failure first (the body was skipped in that case), then
    // the body's failure, then any restore failure.
    set_result?;
    body?;
    restore?;

    // kopia -5 (verified after the window, uncapped again).
    let kopia_after =
        observed_snapshot_count(&client, "e2e-massdel-throttle-verify-2", THROTTLE_SUBPATH).await;
    anyhow::ensure!(
        kopia_after == kopia_before - 5,
        "throttled waves must still delete all 5 kopia snapshots; before={kopia_before} after={kopia_after}"
    );
    Ok(())
}

// --- Scenario 11: snapdel Jobs honor a Persistent moverDefaults.cache (#582) ---

const CACHE_SUBPATH: &str = "massdel-cache";
/// The dedicated snapdel cache PVC's name prefix (`naming::snapdel_cache_pvc_name`
/// in the controller crate, which this crate does not depend on). A deliberate
/// literal: a rename must fail this scenario.
const SNAPDEL_CACHE_PVC_PREFIX: &str = "kopiur-cache-snapdel-";

/// #582: a repository whose `moverDefaults.cache` is `mode: Persistent` (default
/// `maxConcurrentDeleteJobs: 1`) must give its batch delete Jobs a warm, dedicated
/// cache PVC instead of an `emptyDir` that re-downloads the whole index per Job.
/// One manual delete → the batch Job's pod template mounts a
/// `kopiur-cache-snapdel-*` claim; that PVC exists, is owned by the `Repository`, is
/// sized from `capacity`, is NOT the Maintenance cache PVC; and the delete still
/// drains (the mounted cache works, kopia -1). A second wave reuses the SAME claim.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn snapdel_jobs_mount_the_persistent_repository_cache() {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, CACHE_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-massdel-cache-repo";
    const POLICY: &str = "e2e-massdel-cache-pol";
    const SNAPS: [&str; 2] = ["e2e-massdel-cache-1", "e2e-massdel-cache-2"];

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                CACHE_SUBPATH,
                serde_json::json!({
                    "maintenance": { "enabled": false },
                    "moverDefaults": {
                        "cache": { "mode": "Persistent", "capacity": "256Mi" }
                    },
                }),
            )),
        )
        .await
        .expect("create Repository");
    // The overlay must actually land (bare spec fields, not a `spec:` wrapper).
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("Repository should reach Ready");
    let repo = repos.get(REPO).await.expect("get Repository");
    let repo_json = serde_json::to_value(&repo).unwrap_or_default();
    assert_eq!(
        repo_json.pointer("/spec/moverDefaults/cache/mode"),
        Some(&serde_json::json!("Persistent")),
        "the Persistent cache overlay must land on the Repository: {repo_json:#}"
    );
    let repo_uid = repo.uid().expect("Repository uid");

    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({ "retention": { "keepLatest": 20 } }),
            )),
        )
        .await
        .expect("create SnapshotPolicy");

    seed_manual_snapshots(&backups, POLICY, &SNAPS).await;
    let kopia_before =
        observed_snapshot_count(&client, "e2e-massdel-cache-verify-1", CACHE_SUBPATH).await;
    assert_eq!(
        kopia_before, 2,
        "both manual snapshots exist in kopia first"
    );

    let mut claims = BTreeSet::new();
    for snap in SNAPS {
        let uid = BTreeSet::from([snapshot_uid(&backups, snap).await]);
        delete_and_settle(&backups, &[snap]).await;
        let job = find_batch_with_members(&jobs, &uid)
            .await
            .expect("the delete must produce a batch Job");
        let claim = job
            .spec
            .as_ref()
            .and_then(|s| s.template.spec.as_ref())
            .and_then(|p| p.volumes.as_ref())
            .and_then(|vs| {
                vs.iter()
                    .find_map(|v| v.persistent_volume_claim.as_ref())
                    .map(|c| c.claim_name.clone())
            })
            .unwrap_or_else(|| {
                panic!(
                    "the snapdel Job must mount the persistent repository cache, not an \
                     emptyDir (#582); volumes: {:?}",
                    job.spec
                        .as_ref()
                        .and_then(|s| s.template.spec.as_ref())
                        .and_then(|p| p.volumes.clone())
                )
            });
        assert!(
            claim.starts_with(SNAPDEL_CACHE_PVC_PREFIX),
            "the snapdel cache is the dedicated claim, never a backup/Maintenance one: {claim}"
        );
        wait_all_drained(&backups, &[snap], Duration::from_secs(180)).await;
        claims.insert(claim);
    }
    assert_eq!(
        claims.len(),
        1,
        "every delete wave reuses the SAME warm cache claim: {claims:?}"
    );
    let claim = claims.into_iter().next().unwrap();
    let pvc = pvcs
        .get(&claim)
        .await
        .expect("the snapdel cache PVC exists in the Job namespace");
    let owners = pvc.metadata.owner_references.clone().unwrap_or_default();
    assert!(
        owners
            .iter()
            .any(|o| o.kind == "Repository" && o.name == REPO && o.uid == repo_uid),
        "the snapdel cache PVC is owned by its Repository (GC'd with it): {owners:?}"
    );
    assert_eq!(
        pvc.spec
            .as_ref()
            .and_then(|s| s.resources.as_ref())
            .and_then(|r| r.requests.as_ref())
            .and_then(|r| r.get("storage"))
            .map(|q| q.0.as_str()),
        Some("256Mi"),
        "sized from moverDefaults.cache.capacity"
    );

    let kopia_after =
        observed_snapshot_count(&client, "e2e-massdel-cache-verify-2", CACHE_SUBPATH).await;
    assert_eq!(
        kopia_after,
        kopia_before - 2,
        "the cache-backed batch deletes really removed the kopia snapshots"
    );

    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}
