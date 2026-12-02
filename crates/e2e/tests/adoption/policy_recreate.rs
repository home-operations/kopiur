//! Scenario 1 (#210): a recreated policy adopts its history and prunes it.

use super::*;

// --- Scenario 1: the #210 adopt-then-prune acceptance test ------------------------

const S1_SUBPATH: &str = "adopt-prune";

/// THE #210 ACCEPTANCE TEST. A filesystem repo + policy + schedule produce ≥3 REAL
/// distinct kopia snapshots; a fourth is seeded under a NON-matching identity (the
/// negative control). The schedule AND policy are deleted — every config-labeled CR
/// drains, the policy finalizer releases (cascade guard), and kopia is UNCHANGED
/// (safe-default Retain). The policy is then recreated with the SAME identity and a
/// tight `keepLatest: 1`; hands-off it (a) stamps `catalog-scan-requested-at`, (b)
/// rediscovers, (c) adopts the ≥3 matching rows (`origin=adopted`, config-labeled,
/// Succeeded), (d) records `lastAdoptedCount>=3` + a `SnapshotsAdopted` event, and
/// (e) — the assertion that would have FAILED before this branch, because adoption
/// did not exist and the rows would sit as immortal `discovered` entries — prunes
/// kopia history for the identity down to 1, while the non-matching control stays a
/// forced-Retain `discovered` row with its kopia snapshot intact.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn policy_recreate_adopts_and_prunes_history() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, S1_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-adopt-repo";
    const POLICY: &str = "e2e-adopt-pol";
    const NEG_POLICY: &str = "e2e-adopt-neg-pol";
    const SCHED: &str = "e2e-adopt-sched";
    const NEG_SNAP: &str = "e2e-adopt-neg-1";

    // A fast catalog refresh so rediscovery doesn't wait an hour; maintenance off to
    // cut Job churn. No deletionProtection — adoption/prune are operator-internal.
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                S1_SUBPATH,
                serde_json::json!({
                    "maintenance": { "enabled": false },
                    "catalog": { "periodicRefresh": true, "refreshInterval": "30s" }
                }),
            )),
        )
        .await
        .expect("create Repository");
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("Repository should reach Ready");

    // Main recipe: generous retention so no scheduled snapshot is GFS-pruned during
    // seeding; `defaultDeletionPolicy: Delete` so the adopted rows (later) actually
    // delete their kopia data on prune — the #210 proof.
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({ "defaultDeletionPolicy": "Delete", "retention": { "keepLatest": 20 } }),
            )),
        )
        .await
        .expect("create main SnapshotPolicy");

    // The schedule that produces the history (honors "policy + schedule"; deleting it
    // with the policy also regression-guards the cascade).
    schedules
        .create(
            &PostParams::default(),
            &cr::<SnapshotSchedule>(schedule_json(SCHED, POLICY, "* * * * *")),
        )
        .await
        .expect("create SnapshotSchedule");

    // Collect ≥3 Succeeded scheduled snapshots carrying DISTINCT kopia ids.
    let sched_selector = format!("{SCHEDULE_LABEL}={SCHED}");
    let distinct_ids = wait_until(
        "schedule produces ≥3 Succeeded snapshots with distinct kopia ids",
        default_timeout(),
        poll_interval(),
        || {
            let backups = backups.clone();
            let sel = sched_selector.clone();
            async move {
                let list = backups
                    .list(&ListParams::default().labels(&sel))
                    .await?
                    .items;
                let ids: BTreeSet<String> = list
                    .iter()
                    .filter(|b| {
                        serde_json::to_value(b)
                            .unwrap_or_default()
                            .pointer("/status/phase")
                            .and_then(|p| p.as_str())
                            == Some("Succeeded")
                    })
                    .map(snapshot_kopia_id)
                    .filter(|id| !id.is_empty())
                    .collect();
                Ok((ids.len() >= 3).then_some(ids))
            }
        },
    )
    .await
    .expect("the schedule should produce ≥3 Succeeded snapshots with distinct kopia ids");
    assert!(
        distinct_ids.len() >= 3,
        "need ≥3 distinct kopia snapshots; got {distinct_ids:?}"
    );

    // Freeze production, then let any in-flight run settle so the counts are stable.
    schedules
        .patch(
            SCHED,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "schedule": { "suspend": true } } })),
        )
        .await
        .expect("suspend schedule to freeze the produced set");
    // Wait until EVERY scheduled snapshot is in a TERMINAL phase — so no in-flight
    // mover run can still add a kopia snapshot after we count, keeping the produced
    // set and `kopia_before` stable (a fixed sleep can race a slow kind mover Job).
    wait_until(
        "all scheduled snapshots reach a terminal phase after suspend",
        default_timeout(),
        poll_interval(),
        || {
            let backups = backups.clone();
            let sel = sched_selector.clone();
            async move {
                let list = backups
                    .list(&ListParams::default().labels(&sel))
                    .await?
                    .items;
                let all_terminal = list.iter().all(|b| {
                    matches!(
                        serde_json::to_value(b)
                            .unwrap_or_default()
                            .pointer("/status/phase")
                            .and_then(|p| p.as_str()),
                        Some("Succeeded") | Some("Failed")
                    )
                });
                Ok(all_terminal.then_some(()))
            }
        },
    )
    .await
    .expect("scheduled snapshots should settle to terminal phases after suspend");

    // Backdate the produced snapshots across DISTINCT days (reuse the retention
    // primitive) so the original history spans GFS buckets — proving the seeded set
    // is real, calendar-spread history and not a degenerate same-instant burst.
    let produced: Vec<Snapshot> = backups
        .list(&ListParams::default().labels(&sched_selector))
        .await
        .expect("list produced snapshots")
        .items
        .into_iter()
        .filter(|b| {
            serde_json::to_value(b)
                .unwrap_or_default()
                .pointer("/status/phase")
                .and_then(|p| p.as_str())
                == Some("Succeeded")
        })
        .collect();
    for (i, b) in produced.iter().enumerate() {
        let day = format!("2026-03-{:02}T10:00:00Z", i + 1);
        let patch = serde_json::json!({ "status": { "timing": { "endTime": day } } });
        backups
            .patch_status(
                &b.name_any(),
                &PatchParams::default(),
                &Patch::Merge(&patch),
            )
            .await
            .unwrap_or_else(|e| panic!("backdate {} endTime: {e}", b.name_any()));
    }
    let produced_count = produced.len();

    // The NEGATIVE CONTROL: one snapshot under a NON-matching identity. A second
    // policy whose name (⇒ username default) differs gives a distinct kopia identity
    // over the same repo; its snapshot must NEVER be adopted by the main policy.
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                NEG_POLICY,
                "Repository",
                REPO,
                serde_json::json!({ "retention": { "keepLatest": 20 } }),
            )),
        )
        .await
        .expect("create negative-control SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                NEG_SNAP,
                NEG_POLICY,
                serde_json::json!({ "deletionPolicy": "Retain" }),
            )),
        )
        .await
        .expect("create negative-control Snapshot");
    wait_phase(&backups, NEG_SNAP, "Succeeded")
        .await
        .expect("negative-control Snapshot should Succeed");
    let neg_identity = row_identity(
        &backups
            .get(NEG_SNAP)
            .await
            .expect("get negative-control Snapshot"),
    );

    // kopia holds the (≥3) produced snapshots + the 1 negative-control snapshot. Use
    // `>=` (not exact): all produced snapshots share the policy identity and are ALL
    // adopted-then-pruned to 1 later, so the load-bearing proof is the FINAL count
    // (`== 2`) and the UNCHANGED-across-delete count — not the exact starting value.
    let kopia_before = observed_snapshot_count(&client, "e2e-adopt-verify-1", S1_SUBPATH).await;
    assert!(
        kopia_before >= (produced_count + 1) as i64 && kopia_before >= 4,
        "kopia should hold the {produced_count} produced + 1 negative-control snapshot (≥4) before deletion; got {kopia_before}"
    );

    // --- Delete the schedule AND both policies (the cascade + finalizer guard) ---
    schedules
        .delete(SCHED, &DeleteParams::default())
        .await
        .expect("delete the SnapshotSchedule");
    policies
        .delete(POLICY, &DeleteParams::default())
        .await
        .expect("delete the main SnapshotPolicy");
    policies
        .delete(NEG_POLICY, &DeleteParams::default())
        .await
        .expect("delete the negative-control SnapshotPolicy");

    // Every config-labeled CR (both policies) drains, and BOTH policy CRs are gone —
    // the finalizer released (the cascade did not wedge). Generous deadline (kind).
    wait_until(
        "schedule + both policies + all their config-labeled Snapshot CRs drain",
        Duration::from_secs(360),
        poll_interval(),
        || async {
            let main_children = config_labeled(&client, E2E_NAMESPACE, POLICY).await;
            let neg_children = config_labeled(&client, E2E_NAMESPACE, NEG_POLICY).await;
            let pol_gone = policies.get_opt(POLICY).await?.is_none();
            let neg_gone = policies.get_opt(NEG_POLICY).await?.is_none();
            let sched_gone = schedules.get_opt(SCHED).await?.is_none();
            Ok((main_children.is_empty()
                && neg_children.is_empty()
                && pol_gone
                && neg_gone
                && sched_gone)
                .then_some(()))
        },
    )
    .await
    .expect("the policy-deletion cascade must drain every config-labeled CR and RELEASE both policy finalizers");

    // kopia UNCHANGED — the safe-default Retain cascade kept every snapshot.
    let kopia_after_delete =
        observed_snapshot_count(&client, "e2e-adopt-verify-2", S1_SUBPATH).await;
    assert_eq!(
        kopia_after_delete, kopia_before,
        "a Retain-cascade policy+schedule delete MUST NOT touch kopia data; before={kopia_before} after={kopia_after_delete}"
    );

    // --- Recreate the SAME policy with a tight keepLatest: 1 + default adoption ---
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
        .expect("recreate the main SnapshotPolicy");

    let repo_uid = repos
        .get(REPO)
        .await
        .expect("get Repository")
        .uid()
        .expect("Repository uid");

    // (a) the recreated policy requests an on-demand catalog scan on its repository.
    wait_until(
        "recreated policy stamps catalog-scan-requested-at on its repository",
        default_timeout(),
        poll_interval(),
        || async { Ok(scan_requested_annotation(&repos, REPO).await.map(|_| ())) },
    )
    .await
    .expect(
        "the recreated policy must request an on-demand catalog scan (`catalog-scan-requested-at`)",
    );

    // (b) discovered rows materialize — proven by the persistent NEGATIVE CONTROL row
    // (never adopted, so it does not vanish under us like the matching rows do).
    wait_until(
        "the catalog rediscovers the non-matching (negative-control) snapshot as a discovered row",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            let repo_uid = repo_uid.clone();
            let neg_identity = neg_identity.clone();
            async move {
                let rows = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
                    .await
                    .unwrap_or_default();
                Ok(rows
                    .iter()
                    .any(|r| row_identity(r) == neg_identity)
                    .then_some(()))
            }
        },
    )
    .await
    .expect("catalog rediscovery must materialize the retained snapshots as discovered rows");

    // (c)+(e, CR side) retention converges: EXACTLY ONE config-labeled CR remains,
    // and it is an `origin=adopted` / Succeeded row — the adopted history, pruned to
    // keepLatest: 1. (Before this branch there was no adoption: the matching rows
    // would remain immortal `discovered` entries and config-labeled would stay 0.)
    let survivor = wait_until(
        "adopted history converges to exactly one config-labeled Succeeded row",
        Duration::from_secs(420),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                let rows = config_labeled(&client, E2E_NAMESPACE, POLICY).await;
                if rows.len() != 1 {
                    return Ok(None);
                }
                let r = &rows[0];
                let terminal = serde_json::to_value(r)
                    .unwrap_or_default()
                    .pointer("/status/phase")
                    .and_then(|p| p.as_str())
                    == Some("Succeeded")
                    && r.metadata.deletion_timestamp.is_none();
                Ok(terminal.then(|| r.clone()))
            }
        },
    )
    .await
    .expect("GFS retention over the ADOPTED rows must converge to exactly one config-labeled CR");
    assert_eq!(
        survivor.labels().get(ORIGIN_LABEL).map(String::as_str),
        Some("adopted"),
        "the surviving config-labeled row must carry the `origin: adopted` LABEL: {}",
        survivor.name_any()
    );
    assert_eq!(
        status_origin(&survivor),
        "adopted",
        "the surviving row must carry `status.origin: adopted`: {}",
        survivor.name_any()
    );

    // (d) the policy recorded the adoption wave: lastAdoptedCount ≥ 3 + the event.
    wait_until(
        "policy records status.adoption.lastAdoptedCount ≥ 3",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&policies, POLICY).await;
            Ok(s.pointer("/adoption/lastAdoptedCount")
                .and_then(|v| v.as_i64())
                .filter(|&n| n >= 3)
                .map(|_| ()))
        },
    )
    .await
    .expect("status.adoption.lastAdoptedCount must record the ≥3 adopted snapshots");
    assert!(
        event_exists(
            &client,
            E2E_NAMESPACE,
            SNAPSHOTS_ADOPTED_REASON,
            "SnapshotPolicy",
            POLICY
        )
        .await,
        "a `SnapshotsAdopted` Normal event must be published on the recreated policy"
    );

    // (e, kopia side) THE #210 ASSERTION: kopia history is pruned to exactly the
    // policy identity's kept snapshot (1) PLUS the untouched negative control (1) —
    // total 2. Before this branch adoption did not exist, so the ≥3 matching kopia
    // snapshots would remain forever (kopia count would stay at `kopia_before` ≥ 4);
    // that this dropped to 2 proves the adopted rows are now GFS-governed and their
    // kopia data was really deleted. (config-labeled == 1 above ⇒ the pruned adopted
    // CRs' finalizers already released ⇒ their kopia snapshot-deletes completed.)
    let kopia_final = observed_snapshot_count(&client, "e2e-adopt-verify-3", S1_SUBPATH).await;
    assert_eq!(
        kopia_final, 2,
        "kopia must hold exactly 1 (policy-identity, pruned from {produced_count}) + 1 (negative \
         control) = 2 snapshots after adoption+retention; got {kopia_final} (was {kopia_before})"
    );
    assert!(
        (kopia_final as usize) < kopia_before as usize,
        "the adopted history MUST have been pruned kopia-side (the #210 fix): before={kopia_before} after={kopia_final}"
    );

    // The negative control endures: still a forced-Retain `discovered` row, and its
    // kopia snapshot is one of the surviving 2.
    let disc = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
        .await
        .unwrap_or_default();
    let neg_rows: Vec<&Snapshot> = disc
        .iter()
        .filter(|r| row_identity(r) == neg_identity)
        .collect();
    assert_eq!(
        neg_rows.len(),
        1,
        "the non-matching seeded snapshot must remain a single `discovered` row: {neg_identity}"
    );
    let neg = neg_rows[0];
    assert_eq!(
        serde_json::to_value(neg)
            .unwrap_or_default()
            .pointer("/spec/deletionPolicy")
            .and_then(|x| x.as_str()),
        Some("Retain"),
        "the negative-control discovered row must be FORCED deletionPolicy Retain"
    );
    assert_eq!(
        status_origin(neg),
        "discovered",
        "the negative-control row must stay `discovered` (never adopted by a non-matching identity)"
    );

    // Cleanup: discovered rows are forced-Retain (deleting them leaves kopia intact);
    // remove Snapshot CRs BEFORE the Repository (finalizers need it).
    for r in config_labeled(&client, E2E_NAMESPACE, POLICY).await {
        let _ = backups
            .delete(&r.name_any(), &DeleteParams::default())
            .await;
    }
    for r in discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
        .await
        .unwrap_or_default()
    {
        let _ = backups
            .delete(&r.name_any(), &DeleteParams::default())
            .await;
    }
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = wait_until(
        "snapshot CRs drain before repo teardown",
        Duration::from_secs(120),
        poll_interval(),
        || async {
            let live = backups
                .list(&ListParams::default().labels(&format!("{REPOSITORY_UID_LABEL}={repo_uid}")))
                .await?
                .items;
            Ok(live.is_empty().then_some(()))
        },
    )
    .await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}
