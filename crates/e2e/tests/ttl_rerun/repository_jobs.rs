//! A ready `Repository` is not re-bootstrapped after its Job is TTL-reaped.

use super::*;

// ---------------------------------------------------------------------------
// 3. Repository: the Job TTL must not override catalog.refreshInterval.
// ---------------------------------------------------------------------------

/// A Ready, mover-bootstrapped Repository re-scans its catalog by *recycling*
/// the finished bootstrap Job on the `catalog.refreshInterval` cadence — but
/// when the kube TTL reaps that Job first, the buggy no-Job path re-created it
/// unconditionally, pinning the re-scan cadence to the TTL instead of the
/// configured interval. A spec change must still re-bootstrap immediately.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn ready_repository_is_not_rebootstrapped_after_its_job_is_ttl_reaped() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-ttl-boot", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": { "passwordSecretRef": { "name": CREDS_SECRET, "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true },
            // Tiny Job TTL vs the default 1h refreshInterval: the reap fires
            // long before a re-scan is due.
            "moverDefaults": { "ttlSecondsAfterFinished": JOB_TTL_SECONDS }
        }
    });
    recreate(&repos, &cr(repo)).await;
    wait_phase(&repos, "e2e-ttl-boot", "Ready")
        .await
        .expect("repository should reach Ready");

    wait_job_reaped(&jobs, "e2e-ttl-boot-discovery").await;

    // The Repository does not own its bootstrap Job, so the reap does not wake
    // it — force reconciles the way any watch event would. On the buggy code
    // each poke re-created the bootstrap Job within seconds.
    poke(&repos, "e2e-ttl-boot", "1").await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    poke(&repos, "e2e-ttl-boot", "2").await;
    assert_job_stays_gone(
        &jobs,
        "e2e-ttl-boot-discovery",
        "poking a Ready Repository whose refresh is not due",
    )
    .await;

    let after = status_json(&repos, "e2e-ttl-boot").await;
    assert_eq!(
        after.get("phase").and_then(|p| p.as_str()),
        Some("Ready"),
        "phase must stay Ready with no Job present"
    );

    // Counter-assert: a SPEC change (generation bump) must still re-bootstrap —
    // the gate holds only while nothing changed and no refresh is due.
    let patch = serde_json::json!({ "spec": { "catalog": { "refreshInterval": "45m" } } });
    repos
        .patch(
            "e2e-ttl-boot",
            &PatchParams::default(),
            &Patch::Merge(&patch),
        )
        .await
        .expect("patch repository spec.catalog");
    wait_until(
        "spec change re-creates the bootstrap Job",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(jobs
                .get_opt("e2e-ttl-boot-discovery")
                .await?
                .is_some()
                .then_some(()))
        },
    )
    .await
    .expect("a generation bump must re-run the bootstrap");
}
