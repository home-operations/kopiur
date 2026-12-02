//! Maintenance on S3 repositories runs in a mover Job and self-corrects.

use super::*;

/// A `Maintenance` against an object-store repository, with a fast cron so the
/// first slot is immediately due.
fn s3_maintenance_json(name: &str, repo: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": repo },
            // Both fast; the first reconcile runs FULL (preferred, no prior run),
            // which also stamps the quick clock.
            "schedule": {
                "quick": { "cron": "*/5 * * * *" },
                "full": { "cron": "*/5 * * * *" }
            },
            "ownership": { "owner": "kopiur-e2e", "takeoverPolicy": "Force" }
        }
    })
}

/// Regression guard for the headline bug: object-store maintenance was a silent
/// no-op (the reconciler ran `kopia maintenance` in-process for *filesystem*
/// only and just logged "object-store maintenance not run in-process" for S3).
/// Now every backend runs maintenance in a mover Job. This asserts the real
/// path end-to-end: an S3 repo reaches `Ready`, a `Maintenance` spawns a mover
/// Job that connects to MinIO, claims the lease, runs `kopia maintenance`, and
/// PATCHes the status — none of which can happen if maintenance is a no-op.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn s3_maintenance_runs_in_a_mover_job() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO + buckets");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Maintenance gates on repository readiness (G7), so bootstrap an isolated
    // S3 repo (own bucket) to Ready first. Opt OUT of default-managed maintenance
    // (`maintenance.enabled: false`) so the operator does not auto-create a managed
    // `Maintenance` named after the repo — this test drives its OWN explicit
    // `Maintenance` (same name) and would otherwise collide with a 409.
    let repo_json = {
        let mut v = s3_repository_json("e2e-s3-maint", "kopiur-maint", "kopia-s3-creds", true);
        v["spec"]["maintenance"] = serde_json::json!({ "enabled": false });
        // #374: a repository-wide throttle every mover flow must honor. This repo
        // drives TWO of the flows that used to ignore it — the BOOTSTRAP Job below
        // and the MAINTENANCE Job after it — and both are asserted at the mover's
        // own log line further down. Deliberately non-binding (100 MiB/s against
        // an in-cluster MinIO), so it proves the wiring without moving runtimes.
        v["spec"]["moverDefaults"] = serde_json::json!({
            "throttle": {
                "uploadBytesPerSecond": consts::THROTTLE_BYTES_PER_SECOND,
                "downloadBytesPerSecond": consts::THROTTLE_BYTES_PER_SECOND
            }
        });
        v
    };
    repos
        .create(&PostParams::default(), &cr(repo_json))
        .await
        .expect("create S3 Repository");
    wait_phase(&repos, "e2e-s3-maint", "Ready")
        .await
        .expect("S3 Repository should reach Ready via the bootstrap Job");

    // #374 regression guard, flow 1 of 2: the BOOTSTRAP mover applied the
    // repository throttle. Before the fix, bootstrap connected on its own and
    // silently dropped `spec.throttle` — the run still succeeded, which is
    // exactly why only the mover's own log line can prove it.
    kopiur_e2e::wait::wait_for_pod_log(
        &client,
        E2E_NAMESPACE,
        "kopiur.home-operations.com/repository=e2e-s3-maint",
        consts::THROTTLE_APPLIED_LOG,
    )
    .await
    .expect("the bootstrap mover must apply moverDefaults.throttle on its own connect (#374)");

    // Create the explicit Maintenance; the controller spawns a per-slot mover Job.
    // (The operator honors an externally-authored Maintenance even when the repo
    // opted out of managed maintenance — ADR §3.7.)
    maints
        .create(
            &PostParams::default(),
            &cr(s3_maintenance_json("e2e-s3-maint", "e2e-s3-maint")),
        )
        .await
        .expect("create Maintenance");

    // A maintenance mover Job (component=maintenance, instance=the CR) runs to
    // completion — the previously-missing object-store execution.
    wait_until(
        "a maintenance mover Job completes",
        default_timeout(),
        poll_interval(),
        || async {
            let selector = "app.kubernetes.io/component=maintenance,\
                            kopiur.home-operations.com/maintenance=e2e-s3-maint";
            let list = jobs.list(&ListParams::default().labels(selector)).await?;
            let done = list
                .items
                .iter()
                .any(|j| j.status.as_ref().and_then(|s| s.succeeded).unwrap_or(0) >= 1);
            Ok(done.then_some(()))
        },
    )
    .await
    .expect("a maintenance mover Job should run to completion");

    // #374 regression guard, flow 2 of 2: the MAINTENANCE mover applied the same
    // repository throttle on its own connect. A full maintenance rewrites and
    // drops blobs, so this is real backend traffic that used to run uncapped.
    kopiur_e2e::wait::wait_for_pod_log(
        &client,
        E2E_NAMESPACE,
        "app.kubernetes.io/component=maintenance,\
         kopiur.home-operations.com/maintenance=e2e-s3-maint",
        consts::THROTTLE_APPLIED_LOG,
    )
    .await
    .expect("the maintenance mover must apply moverDefaults.throttle on its own connect (#374)");

    // The mover ran `kopia maintenance` against S3 and PATCHed the status: the
    // first run is full (which also stamps quick), and the lease is owned. This
    // can only be true if maintenance actually executed.
    wait_until(
        "Maintenance records a full run and owns the lease",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&maints, "e2e-s3-maint").await;
            let ran = s
                .get("full")
                .and_then(|f| f.get("lastRunAt"))
                .and_then(|v| v.as_str())
                .is_some();
            let owned = condition_field(&s, "LeaseOwned", "status").as_deref() == Some("True");
            Ok((ran && owned).then_some(()))
        },
    )
    .await
    .expect("Maintenance should record a full run and own the lease (proves kopia maintenance ran in the mover Job)");

    let s = status_json(&maints, "e2e-s3-maint").await;
    assert_eq!(
        s.get("ownership")
            .and_then(|o| o.get("owner"))
            .and_then(|v| v.as_str()),
        Some("kopiur-e2e"),
        "ownership.owner must be the claimed lease holder, got {s}"
    );
}

/// #231: `MaintenanceConfigured` must be re-evaluated at STEADY STATE on the object-store
/// path — and the managed `Maintenance` re-applied when it goes missing.
///
/// The reported failure: the condition stuck at `False/MaintenanceDisabled` for two days
/// while the operator-managed `Maintenance` existed, was owned by the repo, held its lease,
/// and ran on schedule. `ensure_maintenance` was only ever reached at the tail of a
/// bootstrap, so a value written during a bootstrap race froze forever — the repo's own
/// `.watches(Maintenance)` requeue landed on a reconcile that early-exits before the check.
///
/// The test reproduces the frozen state structurally: delete the finished bootstrap Job
/// (what the TTL controller does anyway), so the only reconcile left is the steady-state
/// one. Then delete the managed `Maintenance` and prove the operator notices and repairs
/// it. Pre-fix, nothing would ever re-apply it and the condition would never be re-read.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install + MinIO"]
async fn s3_cluster_repository_maintenance_self_corrects_at_steady_state() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("fixtures");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let name = "e2e-crepo-maintcond";
    let _ = crepos.delete(name, &DeleteParams::default()).await;

    // No `maintenance` block at all → default-on, exactly like the report.
    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(
                name,
                "kopiur-crepo-maintcond",
                "kopia-s3-creds",
                true,
            )),
        )
        .await
        .expect("create ClusterRepository with default-on maintenance");

    wait_phase(&crepos, name, "Ready")
        .await
        .expect("the ClusterRepository bootstraps");
    wait_until(
        "MaintenanceConfigured=True",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&crepos, name).await;
            Ok(
                (condition_field(&s, "MaintenanceConfigured", "status").as_deref() == Some("True"))
                    .then_some(()),
            )
        },
    )
    .await
    .expect("a default-on repository reports its managed Maintenance as configured");

    // Reach the frozen state: with the bootstrap Job gone (the TTL controller reaps it in
    // the real world), every later reconcile takes the steady-state early-exit — the one
    // that used to skip the maintenance check entirely.
    let bootstrap_job = format!("{name}-discovery");
    let _ = jobs
        .delete(
            &bootstrap_job,
            &DeleteParams {
                propagation_policy: Some(kube::api::PropagationPolicy::Background),
                ..Default::default()
            },
        )
        .await;
    wait_until(
        "the finished bootstrap Job is reaped",
        default_timeout(),
        poll_interval(),
        || async { Ok(jobs.get_opt(&bootstrap_job).await?.is_none().then_some(())) },
    )
    .await
    .expect("the bootstrap Job is gone, so only steady-state reconciles remain");

    // Now break maintenance out from under the repo.
    maints
        .delete(name, &DeleteParams::default())
        .await
        .expect("delete the operator-managed Maintenance");

    // The steady-state reconcile must re-apply it and keep the condition truthful. This is
    // impossible pre-fix: the Maintenance-watch requeue lands on the early-exit.
    let restored = wait_until(
        "the managed Maintenance is re-applied",
        default_timeout(),
        poll_interval(),
        || async { maints.get_opt(name).await },
    )
    .await
    .expect("the operator re-creates the managed Maintenance it owns");
    assert!(
        restored
            .metadata
            .owner_references
            .as_ref()
            .is_some_and(|o| o
                .iter()
                .any(|r| r.kind == "ClusterRepository" && r.name == name)),
        "the re-applied Maintenance is owned by the repository, not orphaned"
    );

    let s = status_json(&crepos, name).await;
    assert_eq!(
        condition_field(&s, "MaintenanceConfigured", "status").as_deref(),
        Some("True"),
        "the condition must track reality, not freeze at whatever the bootstrap wrote: {s}"
    );
    assert_ne!(
        condition_field(&s, "MaintenanceConfigured", "reason").as_deref(),
        Some("MaintenanceDisabled"),
        "maintenance was never disabled here — that reason is the #231 lie: {s}"
    );

    let _ = crepos.delete(name, &DeleteParams::default()).await;
}
