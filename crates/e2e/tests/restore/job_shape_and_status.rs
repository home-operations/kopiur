//! The restore Job's shape (failure policy, cache, options) and its completed status.

use super::*;

/// `Restore.spec.failurePolicy` drives the restore Job's backoff/deadline (parity
/// with `Snapshot.spec.failurePolicy`).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_failure_policy_sets_job_backoff_and_deadline() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-failpol";
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                name,
                serde_json::json!({
                    "failurePolicy": { "backoffLimit": 4, "activeDeadlineSeconds": 1234 }
                }),
            )),
        )
        .await
        .expect("create Restore with failurePolicy");

    let job = wait_for_job(&jobs, name).await;
    let spec = job.spec.as_ref().expect("job spec");
    assert_eq!(spec.backoff_limit, Some(4), "failurePolicy.backoffLimit");
    assert_eq!(
        spec.active_deadline_seconds,
        Some(1234),
        "failurePolicy.activeDeadlineSeconds"
    );
    cleanup_restore(&restores, name).await;
}

/// `Restore.spec.mover.cache` with `mode: Ephemeral` + a capacity produces a sized
/// generic-ephemeral cache volume on the restore mover pod.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_mover_cache_ephemeral_is_sized() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-cache-eph";
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                name,
                serde_json::json!({
                    "mover": { "cache": { "capacity": "2Gi", "mode": "Ephemeral" } }
                }),
            )),
        )
        .await
        .expect("create Restore with ephemeral cache");

    let job = wait_for_job(&jobs, name).await;
    let vols = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.volumes)
        .unwrap_or_default();
    let cache = vols
        .iter()
        .find(|v| v.name == "kopia-cache")
        .expect("kopia-cache volume");
    let tmpl = cache
        .ephemeral
        .as_ref()
        .and_then(|e| e.volume_claim_template.as_ref())
        .expect("ephemeral cache should use a volumeClaimTemplate");
    let storage = tmpl
        .spec
        .resources
        .as_ref()
        .and_then(|r| r.requests.as_ref())
        .and_then(|r| r.get("storage"))
        .map(|q| q.0.clone());
    assert_eq!(
        storage.as_deref(),
        Some("2Gi"),
        "cache PVC sized to capacity"
    );
    cleanup_restore(&restores, name).await;
}

/// `Restore.spec.mover.cache` with `mode: Persistent` provisions a controller-owned
/// cache PVC the restore mover mounts (warm cache reused across runs).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_mover_cache_persistent_provisions_pvc() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-cache-persist";
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                name,
                serde_json::json!({
                    "mover": { "cache": { "capacity": "2Gi", "mode": "Persistent" } }
                }),
            )),
        )
        .await
        .expect("create Restore with persistent cache");

    let job = wait_for_job(&jobs, name).await;
    let claim = format!("kopiur-cache-{name}");
    // The controller provisioned the cache PVC...
    wait_until(
        &format!("cache PVC {claim} provisioned"),
        default_timeout(),
        poll_interval(),
        || async { Ok(pvcs.get_opt(&claim).await?.map(|_| ())) },
    )
    .await
    .expect("persistent cache PVC should be provisioned");
    // ...and the restore mover mounts it as kopia-cache.
    let mounted = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.volumes)
        .unwrap_or_default()
        .into_iter()
        .find(|v| v.name == "kopia-cache")
        .and_then(|v| v.persistent_volume_claim)
        .map(|p| p.claim_name);
    assert_eq!(
        mounted.as_deref(),
        Some(claim.as_str()),
        "restore mover should mount the persistent cache PVC"
    );
    cleanup_restore(&restores, name).await;
}

/// kstatus Ready conditions on the job-success path (ADR-0005 §2). Regression:
/// the job-terminal transition used to patch `phase: Completed` ALONE — no
/// conditions at all — so `kubectl wait --for=condition=Ready` and Flux/Argo
/// healthChecks could never gate on a completed Restore (observed live: a
/// Completed Restore with `conditions: []`).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_completed_reports_kstatus_ready() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let name = "e2e-r-kstatus";
    cleanup_restore(&restores, name).await;
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(name, serde_json::json!({}))),
        )
        .await
        .expect("create Restore");
    wait_phase(&restores, name, "Completed")
        .await
        .expect("restore must complete");
    // `phase: Completed` is stamped by the mover; the kstatus conditions are
    // healed by the controller's FOLLOW-UP reconcile, which lands a beat after
    // the phase (debounced). Gate on the healed condition, not just the phase —
    // asserting `Ready` right after `wait_phase` races the heal and reads the
    // pre-heal `Ready=False/MoverJobCreated`. Regression: the controller debounce
    // widened that window until the race was lost every run.
    wait_condition(&restores, name, "Ready", "True")
        .await
        .expect("a Completed restore must heal kstatus Ready=True");

    let s = status_json(&restores, name).await;
    assert_eq!(
        condition_field(&s, "Ready", "status").as_deref(),
        Some("True"),
        "status: {s}"
    );
    assert_eq!(
        condition_field(&s, "Ready", "reason").as_deref(),
        Some("RestoreSucceeded"),
        "status: {s}"
    );
    assert_eq!(
        condition_field(&s, "Reconciling", "status").as_deref(),
        Some("False"),
        "status: {s}"
    );
    assert_eq!(
        condition_field(&s, "Stalled", "status").as_deref(),
        Some("False"),
        "status: {s}"
    );
    assert_eq!(
        s.get("observedGeneration").and_then(|g| g.as_i64()),
        Some(1),
        "the Completed patch must stamp observedGeneration; status: {s}"
    );
    cleanup_restore(&restores, name).await;
}

/// M2 flag sweep (issue #216 gap analysis): `Restore.spec.options.{parallel,
/// overwriteFiles,skipTimes}` must reach the mover's work-spec ConfigMap
/// contract (asserted directly on the ConfigMap, mirroring the RepositoryReplication
/// `sync` knobs e2e pattern — the seam where a regression would silently drop
/// the knobs while the run still succeeded) AND the restore must still
/// complete with the snapshot's content intact, proving kopia actually
/// accepted the flags on argv rather than merely that the CRD field parsed.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_options_flag_sweep_reaches_work_spec_and_completes() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let name = "e2e-r-flags";
    cleanup_restore(&restores, name).await;
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                name,
                serde_json::json!({
                    "options": { "parallel": 2, "overwriteFiles": true, "skipTimes": true }
                }),
            )),
        )
        .await
        .expect("create Restore with an options flag sweep");

    // The mover Job (named after the Restore for a pvc-create target) carries
    // the work spec inline in its pod env (#224 — no per-run ConfigMap).
    let job = wait_for_job(&jobs, name).await;
    let raw = job
        .spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.containers.first())
        .and_then(|c| c.env.as_ref())
        .and_then(|env| env.iter().find(|e| e.name == "KOPIUR_WORK_SPEC"))
        .and_then(|e| e.value.clone())
        .expect("restore Job carries the inline work-spec env");
    let spec: serde_json::Value = serde_json::from_str(&raw).expect("work-spec env parses as JSON");
    let restore_op = spec
        .pointer("/operation/restore")
        .unwrap_or(&serde_json::Value::Null);
    assert_eq!(
        restore_op.get("parallel").and_then(|v| v.as_i64()),
        Some(2),
        "options.parallel must reach the mover contract; restore: {restore_op}"
    );
    assert_eq!(
        restore_op.get("overwriteFiles").and_then(|v| v.as_bool()),
        Some(true),
        "options.overwriteFiles must reach the mover contract; restore: {restore_op}"
    );
    assert_eq!(
        restore_op.get("skipTimes").and_then(|v| v.as_bool()),
        Some(true),
        "options.skipTimes must reach the mover contract; restore: {restore_op}"
    );

    // Within the run, kopia must actually accept `--parallel 2 --overwrite-files
    // --skip-times` — a bad flag SHAPE would fail here, not just in the CM check.
    wait_phase(&restores, name, "Completed")
        .await
        .expect("restore with the M2 flag sweep must complete");

    cleanup_restore(&restores, name).await;
}

/// #887 regression: a `Restore` named 67 characters — the length the CLI's
/// default `restore-<source>-<ts>` reached for a replicated snapshot — used to
/// get a mover Job named after it verbatim; the apiserver rejected that Job
/// (422, `job-name` label over 63) and the 422 was retried forever behind
/// `Stalled=False`, so the Restore sat in `Resolving`. The controller now
/// derives a bounded (≤ 57) Job name: the restore must COMPLETE.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn a_67_char_restore_completes_through_a_bounded_job_name() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let name = "e2e-r-long-primary-to-r2-copy-708106a99fb1e68b-88a67726-20261221120";
    assert_eq!(name.len(), 67, "the reporter's default-name length");
    // `restore_json` restores into an operator-created `<name>-dst` PVC. It
    // is not owned by the Restore, so it is deleted here, before (a rerun
    // must not restore into a previous run's volume) and after.
    let target_pvc = format!("{name}-dst");
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    cleanup_restore(&restores, name).await;
    delete_pvc_and_wait_gone(&pvcs, &target_pvc).await;
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(name, serde_json::json!({}))),
        )
        .await
        .expect("create a 67-char Restore");

    wait_phase(&restores, name, "Completed")
        .await
        .expect("a 67-char Restore must complete (it hung in Resolving before #887)");
    wait_condition(&restores, name, "Ready", "True")
        .await
        .expect("the completed Restore heals Ready=True");
    let s = status_json(&restores, name).await;
    assert_eq!(
        condition_field(&s, "Stalled", "status").as_deref(),
        Some("False"),
        "status: {s}"
    );

    // Its mover Job: exactly one, owned by the Restore, with a bounded name.
    let uid = restores
        .get(name)
        .await
        .expect("get Restore")
        .metadata
        .uid
        .expect("uid");
    let owned: Vec<String> = jobs
        .list(&kube::api::ListParams::default())
        .await
        .expect("list Jobs")
        .items
        .into_iter()
        .filter(|j| {
            j.metadata
                .owner_references
                .as_ref()
                .is_some_and(|refs| refs.iter().any(|r| r.uid == uid))
        })
        .filter_map(|j| j.metadata.name)
        .collect();
    assert_eq!(
        owned.len(),
        1,
        "one mover Job, never a duplicate: {owned:?}"
    );
    assert!(
        owned[0].len() <= kopiur_api::consts::JOB_NAME_MAX,
        "the mover Job name is bounded: {} ({} chars)",
        owned[0],
        owned[0].len()
    );
    assert_ne!(
        owned[0], name,
        "the Job is not named after the 67-char Restore"
    );
    cleanup_restore(&restores, name).await;
    delete_pvc_and_wait_gone(&pvcs, &target_pvc).await;
}

/// Delete a PVC (if present) and wait until it is gone.
async fn delete_pvc_and_wait_gone(pvcs: &Api<PersistentVolumeClaim>, name: &str) {
    let _ = pvcs.delete(name, &DeleteParams::default()).await;
    wait_until(
        &format!("PVC {name} deleted"),
        default_timeout(),
        poll_interval(),
        || async { Ok::<_, kube::Error>(pvcs.get_opt(name).await?.is_none().then_some(())) },
    )
    .await
    .unwrap_or_else(|e| panic!("target PVC {name} should delete: {e}"));
}
