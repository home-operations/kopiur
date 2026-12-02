//! Each repository of a multi-repository policy progresses independently:
//! per-repository retention and partial progress while one is down.

use super::*;

/// Per-repo GFS retention (the audit's silent-data-loss guard): `keepLatest: 1`
/// over a two-repository policy keeps ONE CR + ONE manifest PER repository — 2
/// CRs total, never a flat newest-overall single survivor.
///
/// Timing note (m:72761a34): per-repo buckets prune CONCURRENTLY — as soon as a
/// repo's second snapshot succeeds, its first is prunable, independent of the
/// other repo. So this converges on the FINAL state and never asserts a
/// simultaneous backlog.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn multi_repository_retention_keeps_n_per_repo() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_A: &str = "e2e-mr-ret-a";
    const REPO_B: &str = "e2e-mr-ret-b";
    const POLICY: &str = "e2e-mr-ret-pol";

    ensure_ready_repo(&client, REPO_A, "mrepo-ret-a").await;
    ensure_ready_repo(&client, REPO_B, "mrepo-ret-b").await;
    let policies = ensure_multi_policy(
        &client,
        POLICY,
        REPO_A,
        REPO_B,
        serde_json::json!({ "retention": { "keepLatest": 1 } }),
    )
    .await;

    // Two rounds of one pinned child per repo. `deletionPolicy: Delete` so the
    // prune really removes the kopia manifest, not just the CR.
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let rounds = [
        [("e2e-mr-ret-1a", REPO_A), ("e2e-mr-ret-1b", REPO_B)],
        [("e2e-mr-ret-2a", REPO_A), ("e2e-mr-ret-2b", REPO_B)],
    ];
    for round in &rounds {
        for (name, repo) in round {
            create_idempotent(
                &backups,
                &pinned_snapshot_json(
                    name,
                    POLICY,
                    repo,
                    serde_json::json!({ "deletionPolicy": "Delete" }),
                ),
                "create pinned round Snapshot",
            )
            .await;
            wait_phase(&backups, name, "Succeeded")
                .await
                .unwrap_or_else(|e| panic!("round Snapshot {name} should Succeed: {e}"));
        }
    }

    // Converge: exactly the two round-2 survivors, one per repository, fully
    // drained (no deletion in flight). A FLAT keepLatest: 1 would keep only the
    // newest overall (round-2's LAST create) and delete the other repo's round-2
    // row too — losing that repository's only tracked backup.
    wait_until(
        "per-repo keepLatest: 1 converges to one survivor PER repository",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                let rows = children_of(&client, POLICY).await;
                let survivors: BTreeMap<String, String> = rows
                    .iter()
                    .filter(|b| b.metadata.deletion_timestamp.is_none())
                    .map(|b| (b.name_any(), pin_name(b)))
                    .collect();
                let expect: BTreeMap<String, String> = [
                    ("e2e-mr-ret-2a".to_string(), REPO_A.to_string()),
                    ("e2e-mr-ret-2b".to_string(), REPO_B.to_string()),
                ]
                .into();
                Ok((rows.len() == 2 && survivors == expect).then_some(()))
            }
        },
    )
    .await
    .expect(
        "retention must keep exactly one CR per repository (a single flat survivor here \
         means per-repo bucketing regressed — silent data loss for the other repository)",
    );

    // kopia-side truth: each repository retains exactly ONE manifest (the CR
    // finalizer really deleted the pruned round-1 manifests).
    for (verifier, subpath) in [
        ("e2e-mr-ret-a-verify", "mrepo-ret-a"),
        ("e2e-mr-ret-b-verify", "mrepo-ret-b"),
    ] {
        let count = observed_snapshot_count(&client, verifier, subpath).await;
        assert_eq!(
            count, 1,
            "{subpath}: keepLatest: 1 must leave exactly one manifest in EACH repository"
        );
    }

    // The flat bookkeeping sums the per-repo buckets: 2 active CRs.
    wait_until(
        "policy stamps activeSnapshotCount == 2 (one per repo)",
        default_timeout(),
        poll_interval(),
        || {
            let policies = policies.clone();
            async move {
                let s = status_json(&policies, POLICY).await;
                Ok((s
                    .pointer("/retention/activeSnapshotCount")
                    .and_then(|v| v.as_i64())
                    == Some(2))
                .then_some(()))
            }
        },
    )
    .await
    .expect("status.retention.activeSnapshotCount must converge to 2 (1 per repository)");
}

/// One repository down ⇒ partial progress, an actionable gate, and recovery.
///
/// Mechanism for "down" (the least flaky honest lever with precedent): swap
/// repository B's `passwordSecretRef` to a WRONG-password Secret. The spec edit
/// bumps `generation`, the reconciler re-connects, the connect fails, and the
/// phase leaves `Ready` (`Failed`/`Degraded`) — the same failing-connect path
/// the safe-create-guard scenarios exercise. (Deleting the Secret outright does
/// NOT work: a missing Secret is a Transient reconcile error that never patches
/// status, so the phase would stay `Ready` — verified against
/// `io::read_repo_credential` + `error_policy_for`.) Recovery is the reverse
/// patch: generation bumps again, the connect succeeds, `Ready` returns.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn multi_repository_one_repo_down_partial_progress() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_A: &str = "e2e-mr-down-a";
    const REPO_B: &str = "e2e-mr-down-b";
    const POLICY: &str = "e2e-mr-down-pol";
    const SCHED: &str = "e2e-mr-down-sched";
    const BADPW_SECRET: &str = "kopia-mr-badpw";

    ensure_ready_repo(&client, REPO_A, "mrepo-down-a").await;
    ensure_ready_repo(&client, REPO_B, "mrepo-down-b").await;
    ensure_multi_policy(&client, POLICY, REPO_A, REPO_B, serde_json::json!({})).await;

    // Break repository B: a wrong-password Secret + the spec swap.
    {
        use kopiur_e2e::apply::{Fixture, apply_all};
        use kopiur_e2e::builders;
        let fixtures: Vec<Fixture> = vec![
            builders::opaque_secret(
                E2E_NAMESPACE,
                BADPW_SECRET,
                &[("KOPIA_PASSWORD", kopiur_e2e::consts::KOPIA_BADPW)],
            )
            .into(),
        ];
        apply_all(&client, &fixtures)
            .await
            .expect("provision the wrong-password Secret");
    }
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let swap_secret = |secret: &str| {
        serde_json::json!({ "spec": { "encryption": {
            "passwordSecretRef": { "name": secret, "key": "KOPIA_PASSWORD" }
        } } })
    };
    repos
        .patch(
            REPO_B,
            &PatchParams::default(),
            &Patch::Merge(swap_secret(BADPW_SECRET)),
        )
        .await
        .expect("swap repository B to the wrong-password Secret");
    wait_until(
        "repository B leaves Ready (failing connect)",
        default_timeout(),
        poll_interval(),
        || {
            let repos = repos.clone();
            async move {
                let s = status_json(&repos, REPO_B).await;
                let phase = s.get("phase").and_then(|v| v.as_str()).unwrap_or("");
                Ok((!phase.is_empty() && phase != "Ready").then_some(phase.to_string()))
            }
        },
    )
    .await
    .expect("a wrong password must take repository B out of Ready");

    // Fire ONE slot: both children are minted, but only A's can launch.
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &schedules,
        &cr(one_shot_schedule_json(SCHED, POLICY)),
        "create one-shot SnapshotSchedule",
    )
    .await;
    let children = wait_until(
        "the slot still fans out into two children (mint is repo-agnostic)",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                let rows = children_of(&client, POLICY).await;
                Ok((rows.len() == 2).then_some(rows))
            }
        },
    )
    .await
    .expect("a down repository must not stop the slot from minting BOTH children");
    let child = |repo: &str| {
        children
            .iter()
            .find(|c| pin_name(c) == repo)
            .map(|c| c.name_any())
            .unwrap_or_else(|| panic!("a child pinned to {repo} must exist"))
    };
    let (child_a, child_b) = (child(REPO_A), child(REPO_B));

    // Repo A's child succeeds — the ready subset keeps processing.
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_phase(&backups, &child_a, "Succeeded")
        .await
        .expect("repository A's child must Succeed while B is down");

    // Repo B's child parks NON-terminal: Pending + Ready=False/RepositoryNotReady,
    // with the actionable waiting message naming its repository.
    let cond = wait_condition(&backups, &child_b, "Ready", "False")
        .await
        .expect("repository B's child must surface Ready=False while parked");
    assert_eq!(
        cond.get("reason").and_then(|v| v.as_str()),
        Some("RepositoryNotReady"),
        "the parked child's Ready reason must be RepositoryNotReady: {cond}"
    );
    assert!(
        cond.get("message")
            .and_then(|v| v.as_str())
            .is_some_and(|m| m.contains(REPO_B)),
        "the parked child's message must name the waiting repository: {cond}"
    );
    let s = status_json(&backups, &child_b).await;
    assert_eq!(
        s.get("phase").and_then(|v| v.as_str()),
        Some("Pending"),
        "a parked child holds Pending (non-terminal — it must drain on recovery): {s}"
    );

    // The policy raises the RepositoriesReady gate naming repo B (by its
    // normalized key), while keeping the ready subset flowing.
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let gate = wait_condition(&policies, POLICY, "RepositoriesReady", "False")
        .await
        .expect("the policy must surface RepositoriesReady=False while B is down");
    assert_eq!(
        gate.get("reason").and_then(|v| v.as_str()),
        Some("RepositoryNotReady"),
        "gate: {gate}"
    );
    let gate_msg = gate.get("message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        gate_msg.contains(&format!("Repository/{E2E_NAMESPACE}/{REPO_B}")),
        "the gate must name the not-ready repository by key; got: {gate_msg}"
    );
    assert!(
        !gate_msg.contains(&format!("Repository/{E2E_NAMESPACE}/{REPO_A}")),
        "the gate must NOT implicate the healthy repository; got: {gate_msg}"
    );

    // Recovery: restore the good Secret ref; B reconnects, the parked child
    // drains to Succeeded, and the gate clears.
    repos
        .patch(
            REPO_B,
            &PatchParams::default(),
            &Patch::Merge(swap_secret(CREDS_SECRET)),
        )
        .await
        .expect("restore repository B's good Secret ref");
    wait_phase(&repos, REPO_B, "Ready")
        .await
        .expect("repository B must return to Ready after the credential fix");
    wait_phase(&backups, &child_b, "Succeeded")
        .await
        .expect("the parked child must DRAIN to Succeeded once its repository recovers");
    assert!(
        !snapshot_kopia_id(&backups.get(&child_b).await.expect("get child B")).is_empty(),
        "the drained child must own a real kopia id"
    );
    let cleared = wait_condition(&policies, POLICY, "RepositoriesReady", "True")
        .await
        .expect("the gate must clear once every repository is Ready again");
    assert_eq!(
        cleared.get("reason").and_then(|v| v.as_str()),
        Some("AllRepositoriesReady"),
        "cleared gate: {cleared}"
    );

    // Both repositories really hold their child's manifest now.
    for (verifier, subpath) in [
        ("e2e-mr-down-a-verify", "mrepo-down-a"),
        ("e2e-mr-down-b-verify", "mrepo-down-b"),
    ] {
        let count = observed_snapshot_count(&client, verifier, subpath).await;
        assert_eq!(
            count, 1,
            "{subpath}: after recovery each repository holds exactly its child's manifest"
        );
    }
    let _ = schedules.delete(SCHED, &DeleteParams::default()).await;
}
