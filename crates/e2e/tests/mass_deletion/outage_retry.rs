//! A batch delete that hits a repository outage retries once the repository heals.

use super::*;

/// Recursively chmod this scenario's isolated repo dir via a one-shot root busybox
/// Pod (busybox's default uid 0 can chmod files the mover wrote as 65532). `0555`
/// breaks all writes (the batch delete mover then fails EACCES, modelling a backend
/// outage); `0777` restores writability. The Pod is deleted on completion.
async fn chmod_repo(client: &Client, subpath: &str, mode: &str, tag: &str) -> anyhow::Result<()> {
    let pvc = e2e_consts::isolated_repo_pvc(subpath);
    let pod_name = format!("massdel-outage-chmod-{tag}");
    let pod: Pod = builders::one_shot_pod(
        E2E_NAMESPACE,
        &pod_name,
        &["chmod", "-R", mode, e2e_consts::ISOLATED_REPO_PATH],
        &[(pvc.as_str(), e2e_consts::ISOLATED_REPO_PATH)],
    );
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    // Clear any prior same-named chmod pod (restartPolicy Never pods don't self-clean).
    let _ = pods.delete(&pod_name, &DeleteParams::default()).await;
    wait_until(
        &format!("prior chmod pod {pod_name} gone"),
        Duration::from_secs(60),
        poll_interval(),
        || async { Ok(pods.get_opt(&pod_name).await?.is_none().then_some(())) },
    )
    .await?;
    pods.create(&PostParams::default(), &pod).await?;
    wait::pod_succeeded(client, E2E_NAMESPACE, &pod_name).await?;
    let _ = pods.delete(&pod_name, &DeleteParams::default()).await;
    Ok(())
}

// --- Scenario 8: batch delete retries after a repository outage -----------------

const OUTAGE_SUBPATH: &str = "massdel-outage";

/// Fail-safe under a backend outage + convergence after recovery. THREE manual
/// `Succeeded` snapshots on an isolated filesystem repo; then the repo dir is flipped
/// READ-ONLY (`chmod 0555` via a root helper Pod — the runtime analogue of the
/// `/ro-repo` seed) so the batch delete mover fails EACCES on write. Deleting the CRs
/// must: keep them terminating (finalizers HELD, no kopia data touched) while the
/// batch Job fails, is reaped, and refires — observed as ≥2 distinct batch Job
/// GENERATIONS (same member set, different Job UID; the deterministic name is reused).
/// Restoring writability (`chmod 0777`) then drains all three and REALLY deletes the
/// kopia snapshots (count -3).
///
/// The RO flip is confined to THIS scenario's isolated subpath, so a mid-scenario
/// failure that leaves it read-only cannot affect any other scenario or test binary
/// (fresh clusters reseed 0777).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn batch_delete_retries_after_repo_outage() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, OUTAGE_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-massdel-outage-repo";
    const POLICY: &str = "e2e-massdel-outage-pol";
    const NAMES: [&str; 3] = [
        "e2e-massdel-outage-1",
        "e2e-massdel-outage-2",
        "e2e-massdel-outage-3",
    ];

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                OUTAGE_SUBPATH,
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

    let uids = seed_manual_snapshots(&backups, POLICY, &NAMES).await;
    let kopia_before =
        observed_snapshot_count(&client, "e2e-massdel-outage-verify-1", OUTAGE_SUBPATH).await;
    assert_eq!(
        kopia_before, 3,
        "three snapshots must exist before the outage, got {kopia_before}"
    );

    // BREAK the backend: flip the repo dir read-only. The batch delete mover fails
    // EACCES on write against it (like the `/ro-repo` terminal-failure seed).
    chmod_repo(&client, OUTAGE_SUBPATH, "0555", "break")
        .await
        .expect("flip the isolated repo dir read-only");

    delete_and_settle(&backups, &NAMES).await;

    // Observe ≥2 distinct batch Job GENERATIONS (fail → reap → refire) while NO CR
    // drains — every finalizer is held because no kopia delete can succeed.
    let mut generations: BTreeSet<String> = BTreeSet::new();
    let deadline = Instant::now() + Duration::from_secs(480);
    loop {
        for j in my_batch_jobs(&jobs, &uids).await {
            if let Some(u) = j.uid() {
                generations.insert(u);
            }
        }
        for n in NAMES {
            let s = backups
                .get_opt(n)
                .await
                .expect("get Snapshot")
                .unwrap_or_else(|| {
                    panic!("{n} must NOT drain while the backend is broken (fail-safe)")
                });
            assert!(
                s.meta().deletion_timestamp.is_some(),
                "{n} must still be terminating while the backend is broken"
            );
            assert!(
                s.finalizers()
                    .iter()
                    .any(|f| f == SNAPSHOT_CLEANUP_FINALIZER),
                "{n} must still hold its cleanup finalizer while the backend is broken"
            );
        }
        if generations.len() >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected ≥2 batch Job generations (fail→reap→refire) under outage; saw {}",
            generations.len()
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    // RESTORE the backend: writability back. The next refired batch Job connects and
    // deletes for real.
    chmod_repo(&client, OUTAGE_SUBPATH, "0777", "heal")
        .await
        .expect("restore the isolated repo dir writability");

    // Full drain + real kopia deletion after recovery.
    wait_all_drained(&backups, &NAMES, Duration::from_secs(360)).await;
    let kopia_after =
        observed_snapshot_count(&client, "e2e-massdel-outage-verify-2", OUTAGE_SUBPATH).await;
    assert_eq!(
        kopia_after,
        kopia_before - 3,
        "the recovered batch must delete all 3 kopia snapshots; before={kopia_before} after={kopia_after}"
    );

    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}
