//! `maintenance run`.

use super::*;

/// M5: `maintenance run` — the annotation trigger drives a REAL out-of-band
/// mover run through the operator (same lease/single-flight path as cron),
/// answered in `status.manualRun`; `--repository` resolution and `--full` both
/// work end-to-end.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_maintenance_run() {
    use kopiur_api::Maintenance;

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + buckets + source PVC");
    let client = world.client().clone();
    ensure_cli_fixtures(&client).await;

    // The operator default-manages a Maintenance per repository (ADR §3.7);
    // wait for the one covering our repo to be projected.
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "default-managed Maintenance exists",
        default_timeout(),
        poll_interval(),
        || async { Ok(maints.get_opt(REPO).await?.map(|_| ())) },
    )
    .await
    .expect("operator projects the managed Maintenance");

    // --- quick run, addressed by NAME.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "maintenance",
        "run",
        REPO,
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(
        out.success,
        "maintenance run --wait failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(out.stdout.contains("quick run completed"), "{}", out.stdout);
    let m = maints.get(REPO).await.expect("maintenance");
    let manual = m
        .status
        .as_ref()
        .and_then(|s| s.manual_run.as_ref())
        .expect("manualRun status written");
    assert_eq!(
        manual.phase,
        Some(kopiur_api::ManualRunPhase::Succeeded),
        "{manual:?}"
    );
    assert_eq!(manual.mode, Some(kopiur_api::ManualRunMode::Quick));
    let first_request = manual.requested_at.clone().expect("requestedAt pinned");
    // REAL-run proof: the mover only writes lastRunAt when maintenance actually
    // ran — a lease YIELD also reports Succeeded but writes nothing. This is
    // the regression guard for the held_by_other identity bug (kopia's owner
    // vs. the logical lease string), which made every run on a
    // mover-bootstrapped repository yield forever.
    assert!(
        m.status
            .as_ref()
            .and_then(|s| s.quick.as_ref())
            .and_then(|q| q.last_run_at.as_ref())
            .is_some(),
        "quick maintenance must have ACTUALLY run (lastRunAt set): {:?}",
        m.status
    );

    // --- FULL run, addressed via --repository (resolution path), and a NEW
    // requestedAt (the trigger re-arms on a fresh timestamp).
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "maintenance",
        "run",
        "--repository",
        REPO,
        "--full",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(
        out.success,
        "maintenance run --repository --full failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(out.stdout.contains("full run completed"), "{}", out.stdout);
    let m = maints.get(REPO).await.expect("maintenance");
    let manual = m
        .status
        .as_ref()
        .and_then(|s| s.manual_run.as_ref())
        .expect("manualRun status written");
    assert_eq!(manual.mode, Some(kopiur_api::ManualRunMode::Full));
    assert_ne!(
        manual.requested_at.as_ref(),
        Some(&first_request),
        "a new request must carry a new requestedAt"
    );
    assert!(
        m.status
            .as_ref()
            .and_then(|s| s.full.as_ref())
            .and_then(|f| f.last_run_at.as_ref())
            .is_some(),
        "full maintenance must have ACTUALLY run (lastRunAt set): {:?}",
        m.status
    );

    // --- A missing Maintenance is an actionable error.
    let out = run_cli(&["-n", E2E_NAMESPACE, "maintenance", "run", "does-not-exist"]);
    assert!(!out.success);
    assert!(
        out.stderr.contains("\"does-not-exist\" not found"),
        "{}",
        out.stderr
    );
}
