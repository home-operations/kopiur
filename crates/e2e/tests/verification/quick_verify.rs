//! Quick verification and its success expression.

use super::*;

/// Verification (ADR-0005 §4): a `SnapshotPolicy.spec.verification.quick` with an
/// every-minute cron and a `successExpr` over the result drives a `kopia snapshot
/// verify` mover Job; on success the controller stamps `status.lastVerified`.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn verification_quick_with_success_expr_stamps_last_verified() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    // #374: this repository carries a repository-wide throttle, so the verify
    // mover — which owns its OWN connect and used to drop `spec.throttle` on the
    // floor — must apply it. Created HERE rather than through `ensure_seed`,
    // which hardcodes an empty overlay and is create-if-absent; this repo is
    // used by no other scenario, so pre-creating it is race-free. The cap is
    // deliberately non-binding (100 MiB/s over a local hostPath).
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    ensure_repo(&client, "verify").await;
    create_idempotent(
        &repos,
        &cr(repository_json(
            "e2e-verify-repo",
            "verify",
            serde_json::json!({
                "moverDefaults": {
                    "throttle": {
                        "uploadBytesPerSecond": kopiur_e2e::consts::THROTTLE_BYTES_PER_SECOND,
                        "downloadBytesPerSecond": kopiur_e2e::consts::THROTTLE_BYTES_PER_SECOND
                    }
                }
            }),
        )),
        "create the throttled verify Repository",
    )
    .await;
    // The overlay is BARE spec fields; a `{"spec": ...}` wrapper would be dropped
    // by serde AND pruned by the apiserver, leaving a repo with no throttle and a
    // test that asserts nothing. Read it back and prove the field landed.
    let landed = repos
        .get("e2e-verify-repo")
        .await
        .expect("read back the throttled verify Repository");
    assert_eq!(
        landed
            .spec
            .mover_defaults
            .as_ref()
            .and_then(|m| m.throttle.as_ref())
            .and_then(|t| t.upload_bytes_per_second),
        Some(kopiur_e2e::consts::THROTTLE_BYTES_PER_SECOND),
        "moverDefaults.throttle must survive onto the Repository, or the assertion below is vacuous"
    );

    // Seed a real snapshot so quick-verify has something to verify.
    ensure_seed(
        &client,
        "e2e-verify-repo",
        "e2e-verify-policy",
        "e2e-verify-seed",
        "verify",
    )
    .await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    // Patch verification onto the existing policy: every-minute quick verify, gated by
    // a successExpr asserting the verify reported zero errors. Also sets the M3
    // (issue #216 category sweep) tuning knobs — parallel/fileParallelism/
    // fileQueueLength/maxErrors — the regression guard for the dormant-plumbing bug
    // where the controller hardcoded `max_errors: None, parallel: None` regardless
    // of what the CRD carried.
    let patch = serde_json::json!({
        "spec": { "verification": {
            "quick": {
                "schedule": { "cron": "* * * * *" },
                "parallel": 2,
                "fileParallelism": 4,
                "fileQueueLength": 100,
                "maxErrors": 1
            },
            "successExpr": "stats.errors == 0"
        } }
    });
    policies
        .patch(
            "e2e-verify-policy",
            &PatchParams::default(),
            &Patch::Merge(&patch),
        )
        .await
        .expect("patch verification onto the SnapshotPolicy");

    // Within a couple of minutes a quick-verify Job runs and stamps lastVerified.
    wait_until(
        "SnapshotPolicy.status.lastVerified is stamped by a passing quick verify",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&policies, "e2e-verify-policy").await;
            Ok(s.get("lastVerified")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|_| ()))
        },
    )
    .await
    .expect(
        "a passing quick verify (successExpr stats.errors == 0) must stamp status.lastVerified",
    );

    // The work-spec ConfigMap the mover actually ran against carries the tuning
    // knobs — not just that the run succeeded, but that the knobs reached the
    // mover contract (`operation.verify.tier.quick.*`).
    let selector = "app.kubernetes.io/component=verify,\
                    kopiur.home-operations.com/verify=e2e-verify-policy";

    // #374 regression guard: the verify mover applied the repository throttle on
    // its own connect. A capped repo whose verify Job ignores the cap still
    // stamps `lastVerified`, so the mover's log line is the only proof.
    kopiur_e2e::wait::wait_for_pod_log(
        &client,
        E2E_NAMESPACE,
        selector,
        kopiur_e2e::consts::THROTTLE_APPLIED_LOG,
    )
    .await
    .expect("the verify mover must apply moverDefaults.throttle on its own connect (#374)");
    let spec = verify_work_spec_json(&client, selector).await;
    let quick = spec
        .pointer("/operation/verify/tier/quick")
        .unwrap_or(&serde_json::Value::Null);
    assert_eq!(
        quick.get("parallel").and_then(|v| v.as_i64()),
        Some(2),
        "verification.quick.parallel must reach the mover contract; quick: {quick}"
    );
    assert_eq!(
        quick.get("fileParallelism").and_then(|v| v.as_i64()),
        Some(4),
        "verification.quick.fileParallelism must reach the mover contract; quick: {quick}"
    );
    assert_eq!(
        quick.get("fileQueueLength").and_then(|v| v.as_i64()),
        Some(100),
        "verification.quick.fileQueueLength must reach the mover contract; quick: {quick}"
    );
    assert_eq!(
        quick.get("maxErrors").and_then(|v| v.as_i64()),
        Some(1),
        "verification.quick.maxErrors must reach the mover contract; quick: {quick}"
    );

    // Leak guard (the "605 ConfigMaps" fix, #224): a verify slot creates NO
    // per-run ConfigMap at all — the spec rides the Job env. Per-slot names
    // used to accumulate one ConfigMap per slot on the long-lived
    // SnapshotPolicy, forever.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let lp = ListParams::default().labels(
        "app.kubernetes.io/component=verify,\
         kopiur.home-operations.com/verify=e2e-verify-policy",
    );
    for job in jobs.list(&lp).await.expect("list verify Jobs").items {
        let Some(job_name) = job.metadata.name else {
            continue;
        };
        assert!(
            cms.get_opt(&job_name)
                .await
                .expect("query ConfigMap")
                .is_none(),
            "verify slot {job_name} must not create a per-run work-spec ConfigMap (leak guard)"
        );
    }
}

/// GitHub #646: a quick verify of a snapshot taken from an UNCHANGED source
/// passes the documented default `successExpr`.
///
/// kopia's manifest `stats.fileCount` counts only files it READ during the
/// snapshot; a second snapshot of an unchanged source is served entirely from
/// kopia's cache (`fileCount: 0`, `cachedFiles: N`). The quick tier used to
/// report that raw field as `stats.files`, so `stats.files > 0 &&
/// stats.errors == 0` failed forever on a perfectly healthy repository — and
/// the newest manifest of any steady-state source is exactly this shape.
/// `ignoreIdenticalSnapshots` is off by default, so the second Snapshot below
/// writes that cache-hit manifest and the verify resolves to it.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn quick_verify_of_an_unchanged_source_passes_the_default_success_expr_646() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO: &str = "e2e-vfy-cache-repo";
    const POLICY: &str = "e2e-vfy-cache-policy";
    // First snapshot: every file is new, so kopia hashes them all.
    ensure_seed(&client, REPO, POLICY, "e2e-vfy-cache-seed", "vfycache").await;

    // Second snapshot of the same, untouched source: 100% cache hits.
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            "e2e-vfy-cache-second",
            POLICY,
            serde_json::json!({}),
        )),
        "create the second (unchanged-source) Snapshot",
    )
    .await;
    wait_phase(&backups, "e2e-vfy-cache-second", "Succeeded")
        .await
        .expect("the second backup of the unchanged source should succeed");
    // It must have written its OWN manifest — an `Unchanged` (deduped) run
    // would leave the verify resolving to the seed's fully-hashed manifest and
    // this test would prove nothing.
    let seed_id = backups
        .get("e2e-vfy-cache-seed")
        .await
        .expect("read the seed Snapshot")
        .status
        .and_then(|s| s.snapshot)
        .map(|s| s.kopia_snapshot_id);
    let second_id = backups
        .get("e2e-vfy-cache-second")
        .await
        .expect("read the second Snapshot")
        .status
        .and_then(|s| s.snapshot)
        .map(|s| s.kopia_snapshot_id);
    assert!(
        second_id.is_some() && second_id != seed_id,
        "the second run must write a new manifest (got {second_id:?}, seed {seed_id:?})"
    );

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let patch = serde_json::json!({
        "spec": { "verification": {
            "quick": { "schedule": { "cron": "* * * * *" } },
            "successExpr": "stats.files > 0 && stats.errors == 0"
        } }
    });
    policies
        .patch(POLICY, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .expect("patch verification onto the SnapshotPolicy");

    wait_until(
        "SnapshotPolicy.status.lastVerified is stamped by the default-predicate quick verify",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&policies, POLICY).await;
            Ok(s.get("lastVerified")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|_| ()))
        },
    )
    .await
    .expect(
        "a quick verify of a cache-hit snapshot must pass `stats.files > 0 && stats.errors == 0` \
         and stamp status.lastVerified (#646)",
    );
}
