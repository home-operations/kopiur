//! `alert` mode: a wiped repo alerts but stays Ready and is never recreated.

use super::*;

/// The `onFailure: Alert` opt-out: a wiped backend raises `RepositoryVanished`
/// while the repository stays `Ready` (backups keep running) and is never
/// auto-recreated. Under the default `Degrade` mode the same wipe opens the
/// circuit breaker instead — see `repo_breaker.rs`.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn alert_mode_probe_alerts_on_wipe_but_stays_ready_and_never_recreates() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO + buckets");
    let client = world.client().clone();
    let bucket = "kopiur-health-probe";
    let repo = "e2e-health-probe";

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    repos
        .create(
            &PostParams::default(),
            &serde_json::from_value(probe_repository_json(repo, bucket))
                .expect("Repository JSON deserializes"),
        )
        .await
        .expect("create Repository");

    // 1. First bootstrap creates the repo and pins a uniqueId.
    wait_until(
        &format!("{repo} Ready"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_of(&repos.get(repo).await?);
            Ok((s.get("phase").and_then(|p| p.as_str()) == Some("Ready")).then_some(()))
        },
    )
    .await
    .expect("repository becomes Ready");
    let original_unique_id = status_of(&repos.get(repo).await.unwrap())
        .get("uniqueId")
        .and_then(|u| u.as_str())
        .map(str::to_string)
        .expect("Ready repository pins a uniqueId");

    // 1b. #273: the probe must actually FIRE, and keep firing on its 30s cadence.
    //     The churn guards below prove the bootstrap Job stops being recreated; this
    //     proves that was not achieved by simply never probing again. On the buggy
    //     code `lastProbeAt` was never written at all, because the recycle branch
    //     returned before `finalize_*` — the only writer of it.
    let read_last_probe_at = || async {
        Ok(status_of(&repos.get(repo).await?)
            .pointer("/health/lastProbeAt")
            .and_then(|v| v.as_str())
            .map(str::to_string))
    };
    let first_probe_at = wait_until(
        &format!("{repo} status.health.lastProbeAt is stamped"),
        default_timeout(),
        poll_interval(),
        read_last_probe_at,
    )
    .await
    .expect("the probe must finalize and stamp lastProbeAt (#273)");
    wait_until(
        &format!("{repo} status.health.lastProbeAt advances"),
        default_timeout(),
        poll_interval(),
        || async { Ok(read_last_probe_at().await?.filter(|t| *t != first_probe_at)) },
    )
    .await
    .expect("the probe must re-fire on its 30s cadence, not stamp once and stop");

    // 2. Wipe the backend out-of-band: delete every object in the bucket so the
    //    kopia format blob is gone (the backend itself stays reachable).
    let wipe = builders::foreign_kopia_pod(
        E2E_NAMESPACE,
        "e2e-health-probe-wipe",
        &[SeedStep::WipeBucket { bucket }],
    );
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    pods.create(&PostParams::default(), &wipe)
        .await
        .expect("create wipe pod");
    wait::pod_succeeded(&client, E2E_NAMESPACE, "e2e-health-probe-wipe")
        .await
        .expect("wipe pod empties the bucket");

    // 3. The probe must raise RepositoryVanished (backend reachable, repo absent).
    wait_until(
        &format!("{repo} BackendReachable=False/RepositoryVanished"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_of(&repos.get(repo).await?);
            let vanished = condition_field(&s, "BackendReachable", "status").as_deref()
                == Some("False")
                && condition_field(&s, "BackendReachable", "reason").as_deref()
                    == Some("RepositoryVanished");
            Ok(vanished.then_some(()))
        },
    )
    .await
    .expect("probe raises RepositoryVanished after the wipe");

    // 4. The load-bearing assertions: the repository stayed Ready (backups not
    //    paused) and was NEVER recreated (same uniqueId; the backend is still empty
    //    because Part A forbids auto-create over a once-Ready repo).
    let final_status = status_of(&repos.get(repo).await.unwrap());
    assert_eq!(
        final_status.get("phase").and_then(|p| p.as_str()),
        Some("Ready"),
        "phase must stay Ready under onFailure: Alert — the opt-out means a vanish never halts backups"
    );
    assert_eq!(
        final_status.get("uniqueId").and_then(|u| u.as_str()),
        Some(original_unique_id.as_str()),
        "uniqueId must be unchanged — kopiur must NEVER recreate a once-Ready repo"
    );

    // Cleanup (best-effort).
    let _ = repos.delete(repo, &DeleteParams::default()).await;
    let _ = pods
        .delete("e2e-health-probe-wipe", &DeleteParams::default())
        .await;
}
