//! Seeding a repository from a blob mirror, and the empty-source guard.

use super::*;

/// In-pod mount path for a SEED SOURCE mounted beside this repository's own
/// backend. Distinct from [`consts::ISOLATED_REPO_PATH`] on purpose — see the
/// module docs.
const SEED_SOURCE_PATH: &str = "/seed-src";

/// A filesystem `spec.seed.from.backend` over the isolated repo dir `subpath`,
/// mounted at [`SEED_SOURCE_PATH`].
fn seed_from_backend(subpath: &str) -> serde_json::Value {
    serde_json::json!({
        "backend": { "filesystem": {
            "path": SEED_SOURCE_PATH,
            "volume": { "pvc": { "name": consts::isolated_repo_pvc(subpath) } }
        } }
    })
}

/// A repository's `origin: discovered` catalog rows — the `Snapshot` CRs the
/// in-bootstrap catalog scan materializes for history it did not produce (D8:
/// a seed mints no copy CRs of its own; the ordinary scan path adopts them).
async fn discovered_rows(client: &Client, repo_uid: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let selector = format!("{ORIGIN_LABEL}=discovered,{REPOSITORY_UID_LABEL}={repo_uid}");
    api.list(&ListParams::default().labels(&selector))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// The kopia snapshot id recorded on a `Snapshot` (`status.snapshot.kopiaSnapshotID`).
async fn snapshot_kopia_id(api: &Api<Snapshot>, name: &str) -> String {
    status_json(api, name)
        .await
        .pointer("/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// Scenario 1 — the blob-mode disaster-recovery drill, end to end.
///
/// This is #380's acceptance test. Every step is a real operator action:
///
/// 1. the pre-disaster primary: `Repository` + `SnapshotPolicy` + a Snapshot
///    that actually Succeeded (so the repository holds REAL data, not a
///    fixture);
/// 2. a `RepositoryReplication` mirrors it blob-for-blob to a second filesystem
///    repository — the DR survivor;
/// 3. "the cluster is gone": a brand-new `Repository` over an EMPTY dir, with
///    `seed.from.backend` pointed at the mirror;
/// 4. it must reach `Ready` **and** `Seeded=True/Seeded` with a
///    `status.seed.snapshotCount >= 1`, and the catalog scan that runs inside
///    the same bootstrap must materialize the history as `origin: discovered`
///    `Snapshot` CRs;
/// 5. **the proof**: a `fromPolicy` `Restore` against the rebuilt repository,
///    through a policy carrying the pre-disaster identity, resolves the
///    ORIGINAL kopia snapshot id and Completes. Before the fix this repository
///    would have been `Ready` and empty, and this restore would have resolved
///    nothing at all.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn blob_seed_rebuilds_a_repository_from_a_mirror_and_restores_its_history() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const PRIMARY: &str = "e2e-seed-primary";
    const POLICY: &str = "e2e-seed-pol";
    const BACKUP: &str = "e2e-seed-b1";
    const MIRROR_REPL: &str = "e2e-seed-mirror";
    const REBUILT: &str = "e2e-seed-blob";
    const RECOVERY_POLICY: &str = "e2e-seed-recovery-pol";

    // 1. The pre-disaster primary, with real data in it.
    ensure_seed(&client, PRIMARY, POLICY, BACKUP, "seed-primary").await;
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let original_id = snapshot_kopia_id(&backups, BACKUP).await;
    assert!(
        !original_id.is_empty(),
        "the pre-disaster Snapshot must own a real kopia snapshot id"
    );
    let original_identity = snapshot_identity(&backups, BACKUP).await;
    // The recovery policy below reproduces this identity by hand. If either
    // half were missing the override would silently fall back to the DEFAULTS
    // (username <- object name, hostname <- namespace), the recovery policy
    // would resolve a DIFFERENT identity, and the restore below would find
    // nothing — a false failure that looks exactly like the bug under test.
    let (orig_user, orig_host) = (
        original_identity
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        original_identity
            .get("hostname")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    );
    assert!(
        !orig_user.is_empty() && !orig_host.is_empty(),
        "the pre-disaster identity must be fully pinned; got {original_identity}"
    );

    // 2. The surviving mirror: a blob-for-blob `RepositoryReplication` copy.
    ensure_repo(&client, "seed-mirror").await;
    let repls: Api<RepositoryReplication> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repls,
        &cr(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "RepositoryReplication",
            "metadata": { "name": MIRROR_REPL, "namespace": E2E_NAMESPACE },
            "spec": {
                "sourceRef": { "kind": "Repository", "name": PRIMARY },
                "destination": { "filesystem": { "path": SECOND_REPO_PATH, "volume": { "pvc": { "name": consts::isolated_repo_pvc("seed-mirror") } } } },
                "schedule": { "cron": "* * * * *" }
            }
        })),
        "create the mirror RepositoryReplication",
    )
    .await;
    wait_until(
        "the mirror records a successful run (status.lastReplicated)",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repls, MIRROR_REPL).await;
            Ok(s.get("lastReplicated")
                .and_then(|v| v.as_str())
                .filter(|t| !t.is_empty())
                .map(str::to_string))
        },
    )
    .await
    .expect("the mirror should replicate before the disaster");
    // The mirror's CONTENT is what the drill needs, not an ongoing mirror — and
    // "the source cluster is gone" is the premise. Deleting the replication now
    // also keeps a minute-by-minute writer off the PVC the seeding Job is about
    // to read, so nothing in this scenario depends on that being safe.
    let _ = repls.delete(MIRROR_REPL, &DeleteParams::default()).await;

    // 3. The disaster: a brand-new Repository over an EMPTY dir, seeded from
    //    the mirror. `create.enabled` stays on precisely to prove the seed
    //    WINS — a seed-armed bootstrap never falls back to `repository create`,
    //    which is the whole of #380.
    ensure_repo(&client, "seed-blob").await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repos,
        &cr(repository_json(
            REBUILT,
            "seed-blob",
            serde_json::json!({ "seed": { "from": seed_from_backend("seed-mirror") } }),
        )),
        "create the rebuilt Repository with spec.seed",
    )
    .await;
    // Read the seed back off the CR: a mistyped key would be dropped silently
    // by serde AND pruned by the apiserver, and the repository would then
    // bootstrap EMPTY and call itself Ready — #380 re-entered through the test.
    let live = repos
        .get(REBUILT)
        .await
        .expect("get the rebuilt Repository");
    assert!(
        serde_json::to_value(&live.spec)
            .unwrap_or_default()
            .pointer("/seed/from/backend/filesystem/path")
            .is_some(),
        "spec.seed must have survived admission; a dropped seed makes this test vacuous"
    );

    // 4. Seeded, then Ready — in that order, because `Ready` is only flipped by
    //    a bootstrap result written AFTER the seed, the connect and the catalog
    //    listing all succeeded.
    let seeded = wait_seeded(&repos, REBUILT, "True", "Seeded").await;
    assert!(
        seeded
            .get("message")
            .and_then(|v| v.as_str())
            .is_some_and(|m| !m.is_empty()),
        "the Seeded condition must carry a message; got {seeded}"
    );
    wait_phase(&repos, REBUILT, "Ready")
        .await
        .expect("a seeded repository must reach Ready");
    let status = status_json(&repos, REBUILT).await;
    let seed_status = status
        .get("seed")
        .unwrap_or_else(|| panic!("a seeded repository must record status.seed; got {status}"));
    assert_eq!(
        seed_status.get("mode").and_then(|v| v.as_str()),
        Some("blob"),
        "status.seed: {seed_status}"
    );
    assert!(
        seed_status
            .get("snapshotCount")
            .and_then(|v| v.as_i64())
            .is_some_and(|n| n >= 1),
        "the seed must report the history it copied; status.seed: {seed_status}"
    );
    assert!(
        seed_status
            .get("seededAt")
            .and_then(|v| v.as_str())
            .is_some_and(|t| !t.is_empty()),
        "status.seed: {seed_status}"
    );
    let rebuilt_uid = live.uid().expect("the rebuilt Repository has a uid");

    // The in-bootstrap catalog scan must have materialized the seeded history
    // as discovered rows — otherwise the data is there but nothing in the
    // cluster can see it.
    let rows = wait_until(
        "the seeded history materializes as discovered Snapshot CRs",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            let uid = rebuilt_uid.clone();
            async move {
                let rows = discovered_rows(&client, &uid).await;
                Ok((!rows.is_empty()).then_some(rows))
            }
        },
    )
    .await
    .expect("a seeded repository's catalog scan should materialize its history");
    assert!(
        !rows.is_empty(),
        "expected at least one discovered Snapshot for the rebuilt repository"
    );

    // 5. THE PROOF. A policy carrying the pre-disaster identity (the docs'
    //    "identity config must match byte-for-byte" rule, expressed as an
    //    explicit override so the test states what it depends on) plus a
    //    `fromPolicy` Restore against the REBUILT repository.
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &policies,
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            RECOVERY_POLICY,
            "Repository",
            REBUILT,
            serde_json::json!({
                "identity": { "username": orig_user, "hostname": orig_host }
            }),
        )),
        "create the recovery SnapshotPolicy",
    )
    .await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restore = "e2e-seed-blob-restore";
    let _ = restores.delete(restore, &DeleteParams::default()).await;
    create_idempotent(
        &restores,
        &cr(restore_json(
            restore,
            REBUILT,
            serde_json::json!({ "fromPolicy": { "name": RECOVERY_POLICY } }),
        )),
        "create the fromPolicy Restore against the rebuilt repository",
    )
    .await;
    wait_phase(&restores, restore, "Completed")
        .await
        .expect("a fromPolicy restore off a seeded repository must Complete");
    let rs = status_json(&restores, restore).await;
    assert_eq!(
        rs.pointer("/resolved/kopiaSnapshotID")
            .and_then(|v| v.as_str()),
        Some(original_id.as_str()),
        "the restore must resolve the ORIGINAL pre-disaster snapshot — this is the #380 \
         symptom: before the fix the rebuilt repository was Ready and empty, and this \
         resolved nothing. status: {rs}"
    );

    // --- Standing-field no-op (a): `spec.seed` added to a LIVE repository -----
    // A seed is armed only while `status.uniqueId` is unset, so a seed block
    // added to (or left standing on) a repository that is already initialized
    // must change nothing at all: no re-seed, no marker, no new uniqueId. This
    // is what makes `spec.seed` safe to commit unconditionally in GitOps.
    let before = status_json(&repos, PRIMARY).await;
    let unique_id = before
        .get("uniqueId")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        !unique_id.is_empty(),
        "the live primary must already have a pinned uniqueId; status: {before}"
    );
    repos
        .patch(
            PRIMARY,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "seed": { "from": seed_from_backend("seed-mirror") } }
            })),
        )
        .await
        .expect("patch spec.seed onto the live primary");
    // Hold the invariant over a window rather than sampling once: the failure
    // this guards against (a re-seed) takes a reconcile or two to appear.
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        let s = status_json(&repos, PRIMARY).await;
        assert_eq!(
            s.get("uniqueId").and_then(|v| v.as_str()),
            Some(unique_id.as_str()),
            "a standing spec.seed must never re-point a live repository; status: {s}"
        );
        assert!(
            s.pointer("/seed/startedAt").is_none(),
            "a standing spec.seed on a live repository must not arm a seed attempt; status: {s}"
        );
        tokio::time::sleep(poll_interval()).await;
    }
    wait_phase(&repos, PRIMARY, "Ready")
        .await
        .expect("the live primary must stay Ready with a standing spec.seed");

    // --- Standing-field no-op (b): a seed over an ALREADY-INITIALIZED backend --
    // The other half of "never clobbers anything": a FRESH CR (so the seed IS
    // armed) over a backend that already holds a repository. The mover must
    // report the no-op rather than copying over it, and the reason is how a
    // GitOps re-apply of the whole DR bundle stays idempotent.
    const REAPPLIED: &str = "e2e-seed-blob-again";
    create_idempotent(
        &repos,
        &cr(repository_json(
            REAPPLIED,
            "seed-blob",
            serde_json::json!({
                "seed": { "from": seed_from_backend("seed-mirror") },
                // The first CR owns this repository's maintenance; a second
                // manager would only add noise to the assertion below.
                "maintenance": { "enabled": false }
            }),
        )),
        "re-apply the seeded Repository as a fresh CR",
    )
    .await;
    wait_seeded(&repos, REAPPLIED, "True", "AlreadyInitialized").await;
    wait_phase(&repos, REAPPLIED, "Ready")
        .await
        .expect("an already-initialized seed target must still reach Ready");

    let _ = restores.delete(restore, &DeleteParams::default()).await;
}

/// Scenario 3 — a valid but EMPTY seed source must never produce a `Ready`
/// repository.
///
/// The source here is a real, initialized kopia repository that simply holds
/// zero snapshots — a mirror whose replication never ran, which is exactly what
/// a mis-pointed DR manifest looks like. Blocking `Ready` is the intended
/// behaviour (`allowEmptySource` is the explicit opt-out), because the
/// alternative is #380 again: a `Ready` repository with nothing in it.
///
/// The assertion is on the `Seeded=False` **reason** and its remediation text,
/// never on the phase: this state cycles `Initializing` -> `Degraded` as kopiur
/// recycles the Job every ~2 minutes, so a phase assertion would be a coin
/// flip. The reason is stable, and it is the same string the structural-gate
/// registry (and so `kubectl kopiur doctor`) matches on.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn an_empty_seed_source_blocks_ready_and_says_how_to_override_it() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const EMPTY_SOURCE: &str = "e2e-seed-empty-src";
    const TARGET: &str = "e2e-seed-empty-dst";

    // A real kopia repository with no snapshots in it.
    ensure_repo(&client, "seed-empty-src").await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repos,
        &cr(repository_json(
            EMPTY_SOURCE,
            "seed-empty-src",
            serde_json::json!({}),
        )),
        "create the empty source Repository",
    )
    .await;
    wait_phase(&repos, EMPTY_SOURCE, "Ready")
        .await
        .expect("the empty source repository should bootstrap (it is valid, just empty)");

    // Seeding from it must park, loudly.
    ensure_repo(&client, "seed-empty-dst").await;
    create_idempotent(
        &repos,
        &cr(repository_json(
            TARGET,
            "seed-empty-dst",
            serde_json::json!({ "seed": { "from": seed_from_backend("seed-empty-src") } }),
        )),
        "create the Repository seeded from an empty source",
    )
    .await;

    let cond = wait_seeded(&repos, TARGET, "False", "SeedSourceEmpty").await;
    let message = cond
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(
        message.contains("allowEmptySource"),
        "the condition must name the override that unblocks it, or the operator has nowhere \
         to go; message: {message}"
    );
    // ...and the repository must NOT be Ready behind it. Asserted at the moment
    // the reason is observed AND held over a window, because "Ready arrives a
    // beat later" is precisely the bug (#380: Ready with an empty repository).
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let s = status_json(&repos, TARGET).await;
        assert_ne!(
            s.get("phase").and_then(|v| v.as_str()),
            Some("Ready"),
            "a repository whose seed source is empty must never report Ready; status: {s}"
        );
        tokio::time::sleep(poll_interval()).await;
    }

    let _ = repos.delete(TARGET, &DeleteParams::default()).await;
}
