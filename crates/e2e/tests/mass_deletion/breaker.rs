//! The mass-deletion breaker: it holds a bulk external delete until acknowledged,
//! and never holds an operator retention prune.

use super::*;

// --- Scenario 2: mass-deletion breaker holds + ack drains ---------------------

const BREAKER_SUBPATH: &str = "massdel-breaker";

/// A bulk-delete of manual `Snapshot`s at/over the repository breaker threshold is
/// HELD (no kopia data touched), the ack drains the whole wave (and REALLY deletes the
/// kopia snapshots), and a later sub-threshold single delete is not held.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn mass_deletion_breaker_holds_and_ack_drains() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, BREAKER_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-massdel-breaker-repo";
    const POLICY: &str = "e2e-massdel-breaker-pol";
    const NAMES: [&str; 3] = [
        "e2e-massdel-breaker-1",
        "e2e-massdel-breaker-2",
        "e2e-massdel-breaker-3",
    ];

    // threshold: 2 → 3 pending external destructive deletions trip the breaker. A fast
    // catalog refresh so the repo re-reconciles promptly and its (lazy) MassDeletionHeld
    // condition appears without a 5-minute wait; maintenance off to cut Job churn.
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                BREAKER_SUBPATH,
                serde_json::json!({
                    "deletionProtection": { "threshold": 2 },
                    "maintenance": { "enabled": false },
                    "catalog": { "periodicRefresh": true, "refreshInterval": "30s" }
                }),
            )),
        )
        .await
        .expect("create Repository with a threshold-2 breaker");
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("Repository should reach Ready");

    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create SnapshotPolicy");

    // Three manual snapshots (origin manual, deletionPolicy Delete), all Succeeded.
    for n in NAMES {
        backups
            .create(
                &PostParams::default(),
                &cr(snapshot_json(
                    E2E_NAMESPACE,
                    n,
                    POLICY,
                    serde_json::json!({ "deletionPolicy": "Delete" }),
                )),
            )
            .await
            .unwrap_or_else(|e| panic!("create manual Snapshot {n}: {e}"));
    }
    for n in NAMES {
        wait_phase(&backups, n, "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("manual Snapshot {n} should reach Succeeded: {e}"));
    }
    let kopia_before =
        observed_snapshot_count(&client, "e2e-massdel-breaker-verify-1", BREAKER_SUBPATH).await;
    assert_eq!(
        kopia_before, 3,
        "the three manual snapshots must all exist in kopia before the wave, got {kopia_before}"
    );

    // Bulk-delete all three (no schedule involved — the owner-independent breaker
    // path), then SETTLE: wait until all three carry a deletionTimestamp before
    // asserting the hold. Without this, a loaded box can evaluate the breaker before
    // every delete has registered in the store; if too few are pending it reads as
    // sub-threshold and a deletion slips through un-held. The settle pins the full
    // wave first so the assertions below see the real at/over-threshold state.
    delete_and_settle(&backups, &NAMES).await;

    // (a) all three stay terminating with DeletionHeld=True / MassDeletionBreaker.
    for n in NAMES {
        let cond = wait_condition(&backups, n, "DeletionHeld", "True")
            .await
            .unwrap_or_else(|e| panic!("{n} must be HELD by the mass-deletion breaker: {e}"));
        assert_eq!(
            cond.get("reason").and_then(|r| r.as_str()),
            Some("MassDeletionBreaker"),
            "{n} DeletionHeld reason must be MassDeletionBreaker: {cond}"
        );
    }

    // (b) the held message carries the ack annotation name AND an RFC3339 value — the
    // operator-surfaced newest-pending deletionTimestamp. Parse it out.
    let held_status = status_json(&backups, NAMES[0]).await;
    let held_msg = held_status
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("DeletionHeld"))
        })
        .and_then(|c| c.get("message").and_then(|m| m.as_str()))
        .unwrap_or_default()
        .to_string();
    assert!(
        held_msg.contains(ALLOW_MASS_DELETION_ANNOTATION),
        "the held message must name the ack annotation: {held_msg}"
    );
    let ack_value = parse_ack_value(&held_msg)
        .unwrap_or_else(|| panic!("the held message must carry an ack value: {held_msg}"));
    chrono::DateTime::parse_from_rfc3339(&ack_value)
        .unwrap_or_else(|_| panic!("the surfaced ack value must be RFC3339: {ack_value:?}"));

    // (c) the Repository gains MassDeletionHeld=True (lazy — on the repo's own cadence).
    wait_condition(&repos, REPO, MASS_DELETION_HELD_CONDITION, "True")
        .await
        .expect("Repository must surface MassDeletionHeld=True while the wave is held");

    // (d) kopia count UNCHANGED while held.
    let kopia_held =
        observed_snapshot_count(&client, "e2e-massdel-breaker-verify-2", BREAKER_SUBPATH).await;
    assert_eq!(
        kopia_held, kopia_before,
        "NO kopia data may be deleted while the wave is HELD; before={kopia_before} held={kopia_held}"
    );

    // (e) annotate the Repository with the EXACT parsed value → all three drain. The
    // 5-minute held requeue does NOT gate this: the repository-annotation watch
    // (repository_to_deleting_snapshots) re-enqueues the held CRs promptly, so we
    // assert the drain within ~2min of the ack (brief §runtime).
    repos
        .patch(
            REPO,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({
                "metadata": { "annotations": { ALLOW_MASS_DELETION_ANNOTATION: ack_value } }
            })),
        )
        .await
        .expect("acknowledge the mass-deletion wave on the repository");
    for n in NAMES {
        wait_until(
            &format!("{n} drains after the ack"),
            Duration::from_secs(150),
            poll_interval(),
            || async { Ok(backups.get_opt(n).await?.is_none().then_some(())) },
        )
        .await
        .unwrap_or_else(|e| {
            panic!(
                "{n} must drain within ~2min of the ack (repo-annotation watch re-triggers): {e}"
            )
        });
    }
    // The delete REALLY happened: the kopia snapshots dropped by 3.
    let kopia_drained =
        observed_snapshot_count(&client, "e2e-massdel-breaker-verify-3", BREAKER_SUBPATH).await;
    assert_eq!(
        kopia_drained,
        kopia_before - 3,
        "the acked wave must actually delete all 3 kopia snapshots; before={kopia_before} after={kopia_drained}"
    );

    // (f) a NEW single manual snapshot delete (1 < threshold 2) proceeds WITHOUT
    // holding — a below-threshold + stale-ack-inert sanity in one (the stale ack from
    // (e) predates this snapshot, so it cannot be what lets it through).
    const SOLO: &str = "e2e-massdel-breaker-solo";
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                SOLO,
                POLICY,
                serde_json::json!({ "deletionPolicy": "Delete" }),
            )),
        )
        .await
        .expect("create the solo manual Snapshot");
    wait_phase(&backups, SOLO, "Succeeded")
        .await
        .expect("solo Snapshot should reach Succeeded");
    backups
        .delete(SOLO, &DeleteParams::default())
        .await
        .expect("delete the solo Snapshot");
    wait_until(
        "solo sub-threshold delete drains WITHOUT ever being held",
        Duration::from_secs(150),
        poll_interval(),
        || async {
            match backups.get_opt(SOLO).await? {
                Some(s) => {
                    assert!(
                        !snapshot_is_held(&s),
                        "a sub-threshold ({} < 2) single delete must NEVER be held by the breaker",
                        1
                    );
                    Ok(None)
                }
                None => Ok(Some(())),
            }
        },
    )
    .await
    .expect("the solo Snapshot should drain normally, never held");

    // Cleanup.
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}

// --- Scenario 3: retention prune is not held by the breaker -------------------

const PRUNE_SUBPATH: &str = "massdel-prune";

/// Operator GFS prunes bypass the breaker even at an AGGRESSIVE threshold (1): a
/// schedule producing >=3 snapshots is pruned down to `keepLatest: 1` — the excess
/// CRs AND their kopia snapshots are removed — WITHOUT any of them ever surfacing
/// `DeletionHeld`. A pruned CR carries `pruned-by: retention` while terminating
/// (asserted best-effort — the terminating window is short).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn retention_prune_not_held_by_breaker() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, PRUNE_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-massdel-prune-repo";
    const POLICY: &str = "e2e-massdel-prune-pol";
    const SCHED: &str = "e2e-massdel-prune-sched";

    // AGGRESSIVE breaker (threshold: 1) — every EXTERNAL destructive deletion would be
    // held. The point: operator retention prunes bypass the breaker, so GFS still
    // prunes. maintenance off to cut Job churn.
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                PRUNE_SUBPATH,
                serde_json::json!({
                    "deletionProtection": { "threshold": 1 },
                    "maintenance": { "enabled": false }
                }),
            )),
        )
        .await
        .expect("create Repository with a threshold-1 breaker");
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("Repository should reach Ready");

    // GFS keeps exactly 1; produced snapshots delete their kopia data on prune
    // (defaultDeletionPolicy Delete), so the prune is provably a real kopia deletion.
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({ "defaultDeletionPolicy": "Delete", "retention": { "keepLatest": 1 } }),
            )),
        )
        .await
        .expect("create SnapshotPolicy keeping 1");

    schedules
        .create(
            &PostParams::default(),
            &cr::<SnapshotSchedule>(schedule_json(SCHED, POLICY, "* * * * *")),
        )
        .await
        .expect("create SnapshotSchedule");

    let sched_selector = format!("{SCHEDULE_LABEL}={SCHED}");
    // Collect >=3 distinct produced names across the prune window, asserting on every
    // poll that NONE ever carries DeletionHeld=True, and catching (best-effort) a
    // terminating pruned CR's `pruned-by: retention` annotation.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut saw_pruned_by_retention = false;
    let collect_deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let list = backups
            .list(&ListParams::default().labels(&sched_selector))
            .await
            .expect("list produced snapshots")
            .items;
        for b in &list {
            seen.insert(b.name_any());
            assert!(
                !snapshot_is_held(b),
                "a retention-pruned snapshot must NEVER be held by the mass-deletion breaker \
                 (operator prunes bypass it): {}",
                b.name_any()
            );
            if b.meta().deletion_timestamp.is_some()
                && let Some(pb) = b.annotations().get(PRUNED_BY_ANNOTATION)
            {
                assert_eq!(
                    pb, "retention",
                    "a GFS-pruned CR terminating must carry pruned-by: retention, got {pb:?}"
                );
                saw_pruned_by_retention = true;
            }
        }
        if seen.len() >= 3 {
            break;
        }
        assert!(
            Instant::now() < collect_deadline,
            "the schedule should produce >=3 snapshots over a few slots; saw {seen:?}"
        );
        tokio::time::sleep(poll_interval()).await;
    }

    // Suspend so no new snapshots are produced, then let GFS converge to keepLatest=1,
    // still asserting nothing is ever held during the convergence.
    schedules
        .patch(
            SCHED,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "schedule": { "suspend": true } } })),
        )
        .await
        .expect("suspend schedule");

    let converge_deadline = Instant::now() + Duration::from_secs(240);
    let live = loop {
        let list = backups
            .list(&ListParams::default().labels(&sched_selector))
            .await
            .expect("list produced snapshots")
            .items;
        for b in &list {
            assert!(
                !snapshot_is_held(b),
                "a retention-pruned snapshot must NEVER be held by the breaker (convergence): {}",
                b.name_any()
            );
            if b.meta().deletion_timestamp.is_some()
                && let Some(pb) = b.annotations().get(PRUNED_BY_ANNOTATION)
            {
                assert_eq!(pb, "retention", "pruned CR must carry pruned-by: retention");
                saw_pruned_by_retention = true;
            }
        }
        // Only terminal (non-terminating) survivors count toward the settled set.
        let settled: Vec<String> = list
            .iter()
            .filter(|b| b.meta().deletion_timestamp.is_none())
            .map(|b| b.name_any())
            .collect();
        if settled.len() <= 1 && list.len() <= 1 {
            break settled;
        }
        assert!(
            Instant::now() < converge_deadline,
            "GFS retention should prune to keepLatest=1; still {} live: {:?}",
            list.len(),
            list.iter().map(|b| b.name_any()).collect::<Vec<_>>()
        );
        tokio::time::sleep(poll_interval()).await;
    };

    // The prune deleted kopia data too: >=3 produced, but only the kept set survives
    // kopia-side (== the live CR count), which is strictly fewer than produced.
    let kopia_after =
        observed_snapshot_count(&client, "e2e-massdel-prune-verify", PRUNE_SUBPATH).await;
    assert_eq!(
        kopia_after,
        live.len() as i64,
        "kopia must hold exactly the kept snapshots after the prune; live CRs={} kopia={kopia_after}",
        live.len()
    );
    assert!(
        (kopia_after as usize) < seen.len(),
        "the prune must have DELETED kopia snapshots: produced {} distinct, kopia now {kopia_after}",
        seen.len()
    );
    // Best-effort signal (never asserted as required — the terminating window is short).
    if saw_pruned_by_retention {
        eprintln!("observed a terminating GFS-pruned CR carrying pruned-by: retention");
    }

    // Cleanup: remaining Snapshot CRs BEFORE the Repository (finalizers need it).
    for b in backups
        .list(&ListParams::default().labels(&sched_selector))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
    {
        let _ = backups
            .delete(&b.name_any(), &DeleteParams::default())
            .await;
    }
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}
