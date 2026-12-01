//! Deep verification through a scratch restore.

use super::*;

/// Deep verification (ADR-0005 §4): a `SnapshotPolicy.spec.verification.deep` drives
/// a scratch-restore of the latest snapshot into `/scratch`. With `capacity`/
/// `storageClassName` unset the controller mounts a writable `emptyDir` there.
///
/// Regression guard for the production bug (`mkdir /scratch: permission denied`):
/// before the fix the controller mounted nothing at `/scratch`, so the non-root
/// mover could not create the restore target and every deep-verify Job failed.
/// The authoritative end-to-end proof is `status.lastVerified` being stamped — it
/// is only stamped after the scratch-restore succeeds and the (deep-only) CEL
/// `successExpr` over `restored` passes.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn verification_deep_scratch_restore_stamps_last_verified() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    // Seed a real snapshot so deep-verify has something to restore. Distinct
    // names from the quick test so the two can coexist in one cluster.
    ensure_seed(
        &client,
        "e2e-vfy-deep-repo",
        "e2e-vfy-deep-policy",
        "e2e-vfy-deep-seed",
        "vfydeep",
    )
    .await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    // Every-minute deep verify, capacity/storageClassName UNSET -> emptyDir scratch
    // (the path that regressed). The successExpr exercises the deep-only `restored`
    // environment, so a stamped lastVerified proves the scratch-restore ran. Also
    // sets `parallel` (M3 / issue #216 category sweep): deep verify IS a restore
    // under the hood, so this maps to `restore --parallel` in the mover.
    let patch = serde_json::json!({
        "spec": { "verification": {
            "deep": { "schedule": { "cron": "* * * * *" }, "parallel": 2 },
            "successExpr": "restored.files >= 0 && restored.checksumMatches"
        } }
    });
    policies
        .patch(
            "e2e-vfy-deep-policy",
            &PatchParams::default(),
            &Patch::Merge(&patch),
        )
        .await
        .expect("patch deep verification onto the SnapshotPolicy");

    wait_until(
        "SnapshotPolicy.status.lastVerified is stamped by a passing deep scratch-restore",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&policies, "e2e-vfy-deep-policy").await;
            Ok(s.get("lastVerified")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|_| ()))
        },
    )
    .await
    .expect(
        "a passing deep verify must mount a writable /scratch (emptyDir) and stamp \
         status.lastVerified — failure here is the `mkdir /scratch: permission denied` regression",
    );

    // The work-spec ConfigMap carries `parallel` through to the mover contract
    // (`operation.verify.tier.deep.parallel`).
    let selector = "app.kubernetes.io/component=verify,\
                    kopiur.home-operations.com/verify=e2e-vfy-deep-policy";
    let spec = verify_work_spec_json(&client, selector).await;
    let deep = spec
        .pointer("/operation/verify/tier/deep")
        .unwrap_or(&serde_json::Value::Null);
    assert_eq!(
        deep.get("parallel").and_then(|v| v.as_i64()),
        Some(2),
        "verification.deep.parallel must reach the mover contract; deep: {deep}"
    );
}

/// The deep-verify mover inherits the repository's `moverDefaults` — set both the
/// scratch (`moverDefaults.scratch`) and the kopia cache (`moverDefaults.cache`)
/// size/class ONCE on the `Repository`, leave `verification.deep` bare, and the
/// spawned deep-verify Job's `scratch` AND `kopia-cache` volumes must both be sized
/// ephemeral PVCs carrying the inherited `storageClassName` + `capacity`.
///
/// Regression guard for the inheritance wiring (`moverDefaults.scratch ⊂
/// verification.deep`, and `moverDefaults.cache` → verify cache volume). Asserted at
/// the **Job spec** level (no PVC provisioning required), so synthetic StorageClasses
/// are fine and the test stays fast — we only enable `deep` (no `quick`) so the single
/// verify Job is the deep one.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn deep_verify_scratch_inherits_repo_mover_defaults() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed(
        &client,
        "e2e-vfy-inh-repo",
        "e2e-vfy-inh-policy",
        "e2e-vfy-inh-seed",
        "vfyinh",
    )
    .await;

    // Scratch + cache defaults set ONCE on the Repository (the user's "configure it
    // centrally" ask). Synthetic classes are fine — we assert the Job spec, not bound
    // PVCs. cache.mode: Persistent must be COERCED to a per-run ephemeral volume for
    // verify (it must never attach the backup's warm RWO PVC).
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repo_patch = serde_json::json!({
        "spec": { "moverDefaults": {
            "scratch": {
                "capacity": "1Gi",
                "storageClassName": "e2e-scratch-class"
            },
            "cache": {
                "capacity": "2Gi",
                "storageClassName": "e2e-cache-class",
                "mode": "Persistent"
            }
        } }
    });
    repos
        .patch(
            "e2e-vfy-inh-repo",
            &PatchParams::default(),
            &Patch::Merge(&repo_patch),
        )
        .await
        .expect("patch moverDefaults.scratch + moverDefaults.cache onto the Repository");

    // Enable ONLY deep verify, with a bare schedule — scratch size/class come entirely
    // from the inherited repo default.
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policy_patch = serde_json::json!({
        "spec": { "verification": { "deep": { "schedule": { "cron": "* * * * *" } } } }
    });
    policies
        .patch(
            "e2e-vfy-inh-policy",
            &PatchParams::default(),
            &Patch::Merge(&policy_patch),
        )
        .await
        .expect("patch verification.deep onto the SnapshotPolicy");

    // The only verify Job is the deep one (no quick configured). Wait for it to appear.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let selector = "app.kubernetes.io/component=verify,\
                    kopiur.home-operations.com/verify=e2e-vfy-inh-policy";
    let job = wait_until(
        "deep-verify mover Job created",
        default_timeout(),
        poll_interval(),
        || async {
            let lp = ListParams::default().labels(selector);
            Ok(jobs.list(&lp).await?.items.into_iter().next())
        },
    )
    .await
    .expect("a deep-verify Job should be spawned");

    // The inherited capacities make BOTH the scratch and the kopia cache sized
    // ephemeral PVCs (not emptyDirs), carrying the repo-default class + capacity.
    let scratch = job_scratch_volume(&job).expect("deep-verify Job must mount a 'scratch' volume");
    let (scratch_class, scratch_cap) = ephemeral_class_and_capacity(&scratch).expect(
        "inherited scratch capacity must make scratch a sized ephemeral PVC, not an emptyDir",
    );
    assert_eq!(
        scratch_class.as_deref(),
        Some("e2e-scratch-class"),
        "scratch PVC must inherit moverDefaults.scratch.storageClassName"
    );
    assert_eq!(
        scratch_cap.as_deref(),
        Some("1Gi"),
        "scratch PVC must inherit moverDefaults.scratch.capacity"
    );

    let cache = job_cache_volume(&job).expect("deep-verify Job must mount a 'kopia-cache' volume");
    let (cache_class, cache_cap) = ephemeral_class_and_capacity(&cache).expect(
        "inherited cache capacity must make the verify cache a sized EPHEMERAL PVC \
         (a Persistent moverDefaults.cache is coerced to ephemeral for verify), not an emptyDir",
    );
    assert_eq!(
        cache_class.as_deref(),
        Some("e2e-cache-class"),
        "verify cache PVC must inherit moverDefaults.cache.storageClassName"
    );
    assert_eq!(
        cache_cap.as_deref(),
        Some("2Gi"),
        "verify cache PVC must inherit moverDefaults.cache.capacity"
    );
}
