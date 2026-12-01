//! Repository status and parameters: kstatus `Ready`, the index-blob warning and
//! epoch parameters.

use super::*;

/// kstatus `Ready` (ADR-0005 §2): once a Repository is Ready and a SnapshotPolicy is
/// reconciled, the SnapshotPolicy carries a `Ready=True` condition AND a Succeeded
/// Snapshot does too — so `kubectl wait --for=condition=Ready` (and Flux/Argo health)
/// work. We assert the condition the way `kubectl wait` reads it.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn kstatus_ready_condition_present_for_wait() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed(
        &client,
        "e2e-ready-repo",
        "e2e-ready-policy",
        "e2e-ready-seed",
        "kstatus",
    )
    .await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // The SnapshotPolicy reaches Ready=True (its Repository is Ready, retention enforced).
    wait_condition(&policies, "e2e-ready-policy", "Ready", "True")
        .await
        .expect(
            "SnapshotPolicy must carry Ready=True so `kubectl wait --for=condition=Ready` works",
        );
    // A Succeeded Snapshot also carries Ready=True (kstatus on the data resource).
    wait_condition(&backups, "e2e-ready-seed", "Ready", "True")
        .await
        .expect("a Succeeded Snapshot must carry Ready=True");

    // Cleanup leaves the seed for reuse (E2E_NAMESPACE persists); nothing to delete.
}

/// Index-blob health (ADR-0005 §13): a repository whose content-index blob count
/// crosses `spec.health.indexBlobWarnThreshold` must surface it non-blockingly —
/// `status.storageStats.indexBlobCount`, an `IndexBlobHealth=False` condition
/// (reason `TooManyIndexBlobs`), and a Kubernetes **Warning** event — while
/// staying `Ready`. This is the symptom side of the maintenance-not-compacting
/// problem that wedged a real cluster at 1448 index blobs.
///
/// We drive it deterministically: kopia adds an index blob per snapshot session
/// (no maintenance compacts them here), so a couple of seeded snapshots push the
/// count above a threshold of 1. We start the threshold high (healthy), seed the
/// snapshots, then lower it to 1 — the spec edit bumps `generation`, which
/// recycles the bootstrap Job (`bootstrap_recycle_due`) for a fresh count read,
/// and exercises the healthy→unhealthy transition that gates the one-shot event.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn too_many_index_blobs_warns_without_blocking_ready() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_repo(&client, "idxhealth").await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let events: Api<Event> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Repository over the isolated `idxhealth` repo, with the warning threshold
    // set HIGH so it starts healthy (a freshly-created repo has ~1 index blob).
    let repo = "e2e-idx-repo";
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                repo,
                "idxhealth",
                serde_json::json!({ "health": { "indexBlobWarnThreshold": 100 } }),
            )),
        )
        .await
        .expect("create Repository with health threshold");
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("repo should connect to Ready");

    // Seed two snapshots so the index-blob count climbs above 1 (one index blob
    // per snapshot session; nothing compacts them mid-test).
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-idx-policy",
                "Repository",
                repo,
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    for snap in ["e2e-idx-snap-1", "e2e-idx-snap-2"] {
        backups
            .create(
                &PostParams::default(),
                &cr(snapshot_json(
                    E2E_NAMESPACE,
                    snap,
                    "e2e-idx-policy",
                    serde_json::json!({}),
                )),
            )
            .await
            .expect("create Snapshot");
        wait_phase(&backups, snap, "Succeeded")
            .await
            .expect("seed Snapshot Succeeded");
    }

    // Lower the threshold to 1. The spec edit bumps generation → recycles the
    // bootstrap Job → fresh index_blob_count read against the now-1 threshold.
    repos
        .patch(
            repo,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "health": { "indexBlobWarnThreshold": 1 } }
            })),
        )
        .await
        .expect("patch threshold to 1");

    // The IndexBlobHealth condition flips False with reason TooManyIndexBlobs.
    let cond = wait_condition(&repos, repo, "IndexBlobHealth", "False")
        .await
        .expect("a repo over the index-blob threshold must surface IndexBlobHealth=False");
    assert_eq!(
        cond.get("reason").and_then(|r| r.as_str()),
        Some("TooManyIndexBlobs"),
        "the index-blob warning reason must be TooManyIndexBlobs"
    );

    // The observed count is stamped on status and is above the threshold.
    let s = status_json(&repos, repo).await;
    let count = s
        .get("storageStats")
        .and_then(|ss| ss.get("indexBlobCount"))
        .and_then(|c| c.as_i64())
        .unwrap_or(0);
    assert!(
        count >= 2,
        "status.storageStats.indexBlobCount must reflect the seeded snapshots (got {count}); status={s}"
    );

    // The repository stays Ready — the warning is informational, NOT an outage,
    // so GitOps health gates are not tripped.
    assert_eq!(
        s.get("phase").and_then(|p| p.as_str()),
        Some("Ready"),
        "too many index blobs must NOT take the repository out of Ready"
    );

    // A Warning event with the machine-readable reason is published on the repo.
    wait_until(
        "a TooManyIndexBlobs Warning event is published for the Repository",
        default_timeout(),
        poll_interval(),
        || async {
            let list = events.list(&ListParams::default()).await?;
            let found = list.items.iter().any(|e| {
                e.type_.as_deref() == Some("Warning")
                    && e.reason.as_deref() == Some("TooManyIndexBlobs")
                    && e.regarding.as_ref().and_then(|r| r.name.as_deref()) == Some(repo)
            });
            Ok(found.then_some(()))
        },
    )
    .await
    .expect("the index-blob-health Warning event must be published");

    // Cleanup: remove the snapshots (Retain → no kopia delete) and the repo.
    for snap in ["e2e-idx-snap-1", "e2e-idx-snap-2"] {
        let _ = backups.delete(snap, &DeleteParams::default()).await;
    }
    let _ = policies
        .delete("e2e-idx-policy", &DeleteParams::default())
        .await;
    let _ = repos.delete(repo, &DeleteParams::default()).await;
}

/// **Repository parameters (#258).** `spec.parameters.epoch.minDuration` reaches the kopia
/// repository and is mirrored back into `status.parameters.epoch`; editing it re-applies.
///
/// The reported dead end was structural: kopia cannot compact an index blob until its epoch
/// closes, an epoch cannot close before `MinEpochDuration` (24h by default) however many
/// blobs pile up, and compaction then trails two epochs behind. A busy fleet is therefore
/// pinned at thousands of uncompacted blobs by the gate alone, and no maintenance schedule
/// can help — the only fix was an out-of-band `kopia repository set-parameters`, invisible
/// to GitOps and silently reverted by a re-bootstrap.
///
/// Why e2e: the units here are where this breaks, and none of them are checkable in a unit
/// test. kopia takes Go duration strings and REJECTS a bare number, reports back
/// nanoseconds under Go-PascalCase keys, and means MiB when its flag says `-mb`. Only a real
/// kopia can confirm the round trip actually closes.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn repository_epoch_parameters_apply_and_mirror_into_status() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_repo(&client, "epochparams").await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repo = "e2e-epoch-repo";

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                repo,
                "epochparams",
                // 6h is the reporter's fix: a quarter of kopia's 24h gate, so epochs close
                // (and blobs become compactable) four times as often.
                serde_json::json!({ "parameters": { "epoch": { "minDuration": "6h" } } }),
            )),
        )
        .await
        .expect("create Repository with spec.parameters.epoch");
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("a repository declaring epoch parameters must still bootstrap to Ready");

    // The declared value LANDED — this is the assertion the whole feature exists for.
    let epoch = wait_until(
        "status.parameters.epoch mirrored",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, repo).await;
            Ok(s.get("parameters").and_then(|p| p.get("epoch")).cloned())
        },
    )
    .await
    .expect("the bootstrap must mirror the repository's observed epoch parameters");

    assert_eq!(
        epoch.get("minDuration").and_then(|v| v.as_str()),
        Some("6h"),
        "spec.parameters.epoch.minDuration must reach kopia and be reported back — kopia \
         stores it as 21600000000000ns, so this also proves the ns→Go-duration render \
         round-trips: {epoch:#}"
    );
    // Untouched parameters keep kopia's defaults: `absent` means "don't touch", never
    // "reset to something kopiur thinks is right".
    assert_eq!(
        epoch.get("refreshFrequency").and_then(|v| v.as_str()),
        Some("20m"),
        "an undeclared parameter must be left at kopia's default: {epoch:#}"
    );
    assert_eq!(
        epoch.get("advanceOnSizeMiB").and_then(|v| v.as_i64()),
        Some(10),
        "kopia reports 10485760 BYTES here; a MiB conversion (÷1048576) yields 10, a MB one \
         (÷1e6) yields ~10.49 and would make the drift check re-apply forever: {epoch:#}"
    );
    assert_eq!(
        epoch.get("cleanupSafetyMargin").and_then(|v| v.as_str()),
        Some("4h"),
        "observed-but-not-settable parameters are still reported: {epoch:#}"
    );

    // An edit re-applies: the generation bump recycles the bootstrap Job, which re-reads,
    // sees drift, and calls set-parameters again. This is what makes the setting GitOps-
    // owned rather than a one-shot at create time — the property the out-of-band workaround
    // could never have.
    repos
        .patch(
            repo,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "parameters": { "epoch": { "minDuration": "12h" } } }
            })),
        )
        .await
        .expect("patch minDuration to 12h");
    wait_until(
        "status.parameters.epoch.minDuration re-applied as 12h",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, repo).await;
            let got = s
                .get("parameters")
                .and_then(|p| p.get("epoch"))
                .and_then(|e| e.get("minDuration"))
                .and_then(|v| v.as_str())
                .map(String::from);
            Ok((got.as_deref() == Some("12h")).then_some(()))
        },
    )
    .await
    .expect(
        "editing spec.parameters.epoch must re-apply to the live repository — a value that \
         only landed at create time would be silently reverted by any re-bootstrap, which is \
         exactly why the out-of-band set-parameters workaround was unusable",
    );

    let _ = repos.delete(repo, &DeleteParams::default()).await;
}

/// A repository that declares NO `spec.parameters` must be left entirely alone: kopia's
/// defaults intact, and no `set-parameters` call at all. That call rewrites the format blob
/// and invalidates every other kopia client's cached copy of it, so the inert case has to be
/// genuinely inert — not "applies the same values back".
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn a_repository_without_parameters_keeps_kopias_defaults() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    // Its OWN repo, not the one the test above MUTATES: an isolated hostPath dir is
    // one kopia repository, so sharing `epochparams` would let that test's
    // minDuration: 6h leak in here and this assertion would depend on test ORDER.
    ensure_repo(&client, "epochparams-default").await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repo = "e2e-epoch-default-repo";

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                repo,
                "epochparams-default",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Repository with no spec.parameters");
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("Repository should bootstrap to Ready");

    let epoch = wait_until(
        "status.parameters.epoch mirrored",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, repo).await;
            Ok(s.get("parameters").and_then(|p| p.get("epoch")).cloned())
        },
    )
    .await
    .expect("the observed parameters are mirrored even when none are declared");

    assert_eq!(
        epoch.get("minDuration").and_then(|v| v.as_str()),
        Some("24h"),
        "kopia's own default must be untouched when nothing is declared: {epoch:#}"
    );

    let _ = repos.delete(repo, &DeleteParams::default()).await;
}
