//! Deleting a `SnapshotPolicy`: the default cascade cleans its CRs and keeps kopia data.

use super::*;

// --- Scenario 10: policy-cascade (Retain) cleans CRs, keeps kopia, re-catalogs --

const POLCASC_RETAIN_SUBPATH: &str = "polcasc-retain";

/// Deleting a `SnapshotPolicy` whose `onPolicyDelete` is the safe-default `Retain`
/// removes EVERY `Snapshot` CR carrying its config label — a schedule-produced one AND
/// a MANUAL one created by plain apply with only a `spec.policyRef` (proving the M0
/// webhook config-label stamp end-to-end) — WITHOUT hanging the policy finalizer or
/// touching kopia. Each cascaded CR fires a `SnapshotRetainedOnPolicyDelete` Warning;
/// the retained kopia snapshots re-catalog as `discovered`; and a pre-existing
/// (different-identity) discovered row is untouched throughout.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn policy_cascade_delete_cleans_crs_keeps_kopia() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, POLCASC_RETAIN_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-polcasc-retain-repo";
    const POLICY: &str = "e2e-polcasc-retain-pol";
    const SCHED: &str = "e2e-polcasc-retain-sched";
    const SEED_POL: &str = "e2e-polcasc-retain-seed-pol";
    const SEED_SNAP: &str = "e2e-polcasc-retain-seed-1";
    const MANUAL: &str = "e2e-polcasc-retain-manual";

    // Fast catalog refresh so rediscovery is prompt; maintenance off. NO
    // deletionProtection — the Retain cascade never counts against the breaker.
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                POLCASC_RETAIN_SUBPATH,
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
    let repo_uid = repos
        .get(REPO)
        .await
        .expect("get Repository")
        .uid()
        .expect("Repository uid");

    // Main policy: onPolicyDelete unset ⇒ Retain default; generous retention.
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

    // Pre-existing DISCOVERED row (different identity): a seed policy produces one
    // snapshot; deleting its CR (Retain) re-catalogs it as a discovered row, then the
    // seed policy is removed so NO live policy matches its identity (it must never be
    // adopted or cascaded — it is the untouched control).
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                SEED_POL,
                "Repository",
                REPO,
                serde_json::json!({ "retention": { "keepLatest": 20 } }),
            )),
        )
        .await
        .expect("create seed SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                SEED_SNAP,
                SEED_POL,
                serde_json::json!({ "deletionPolicy": "Retain" }),
            )),
        )
        .await
        .expect("create seed Snapshot");
    wait_phase(&backups, SEED_SNAP, "Succeeded")
        .await
        .expect("seed Snapshot should Succeed");
    // Retire the SEED POLICY (Retain cascade keeps the child's kopia snapshot) BEFORE
    // the snapshot re-catalogs. This is load-bearing: a LIVE identity-matching policy
    // would AUTO-ADOPT the re-cataloged snapshot (flipping it out of `discovered`), so
    // the seed policy must be gone first for the seed to persist as the untouched
    // `discovered` control. A terminating policy never runs the adoption path.
    policies
        .delete(SEED_POL, &DeleteParams::default())
        .await
        .expect("delete the seed SnapshotPolicy (Retain cascade ⇒ kopia kept ⇒ rediscovered)");
    let seed_row = wait_until(
        "the seed snapshot re-catalogs as a discovered row once the seed policy is retired",
        default_timeout(),
        poll_interval(),
        || {
            let backups = backups.clone();
            let policies = policies.clone();
            let repo_uid = repo_uid.clone();
            async move {
                // Only accept the discovered row once SEED_POL is fully gone, so no
                // live matcher can adopt it out from under this control.
                if policies.get_opt(SEED_POL).await?.is_some() {
                    return Ok(None);
                }
                let rows = repo_discovered_rows(&backups, &repo_uid).await;
                Ok(rows.into_iter().next())
            }
        },
    )
    .await
    .expect("the seed snapshot must re-catalog as a discovered row (no live policy to adopt it)");
    let seed_disc_name = seed_row.name_any();
    let seed_uid = seed_row.uid().expect("seed discovered row uid");

    // Schedule-produced child.
    schedules
        .create(
            &PostParams::default(),
            &cr::<SnapshotSchedule>(schedule_json(SCHED, POLICY, "* * * * *")),
        )
        .await
        .expect("create SnapshotSchedule");
    let sched_selector = format!("{SCHEDULE_LABEL}={SCHED}");
    wait_until(
        "the schedule produces ≥1 Succeeded snapshot",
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
                let ok = list.iter().any(|b| {
                    serde_json::to_value(b)
                        .unwrap_or_default()
                        .pointer("/status/phase")
                        .and_then(|p| p.as_str())
                        == Some("Succeeded")
                });
                Ok(ok.then_some(()))
            }
        },
    )
    .await
    .expect("the schedule should produce a Succeeded snapshot");
    // Freeze production so counts are stable across the cascade.
    schedules
        .patch(
            SCHED,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "schedule": { "suspend": true } } })),
        )
        .await
        .expect("suspend schedule");

    // MANUAL snapshot by plain apply with ONLY a policyRef (no config label): the
    // admission webhook must STAMP the config label so it is GFS/cascade-visible.
    let created: Snapshot = backups
        .create(
            &PostParams::default(),
            &cr::<Snapshot>(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Snapshot",
                "metadata": { "name": MANUAL, "namespace": E2E_NAMESPACE },
                "spec": { "policyRef": { "name": POLICY }, "deletionPolicy": "Delete" }
            })),
        )
        .await
        .expect("create the manual Snapshot with only a policyRef");
    assert_eq!(
        created.labels().get(CONFIG_LABEL).map(String::as_str),
        Some(POLICY),
        "the admission webhook must STAMP the config label on a policyRef-only manual Snapshot \
         (M0), or it would be invisible to GFS retention and the policy cascade"
    );
    wait_phase(&backups, MANUAL, "Succeeded")
        .await
        .expect("the manual Snapshot should Succeed");

    // The config-labeled child set the cascade must clean (scheduled + manual).
    let child_names: Vec<String> = config_children(&backups, POLICY)
        .await
        .iter()
        .map(|b| b.name_any())
        .collect();
    assert!(
        child_names.len() >= 2 && child_names.iter().any(|n| n == MANUAL),
        "expected ≥2 config-labeled children (scheduled + the stamped manual); got {child_names:?}"
    );

    let kopia_before = observed_snapshot_count(
        &client,
        "e2e-polcasc-retain-verify-1",
        POLCASC_RETAIN_SUBPATH,
    )
    .await;
    assert!(
        kopia_before >= 3,
        "kopia should hold the scheduled + manual + seed snapshots (≥3) before the cascade; got {kopia_before}"
    );

    // Delete ONLY the main policy.
    policies
        .delete(POLICY, &DeleteParams::default())
        .await
        .expect("delete the main SnapshotPolicy (the cascade trigger)");

    // Drain: every config-labeled child gone AND the policy finalizer released, while
    // the pre-existing discovered row endures with its ORIGINAL uid throughout (a
    // cascade wrongly touching it would delete/replace it).
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let seed_now = backups
            .get_opt(&seed_disc_name)
            .await
            .expect("get seed discovered row");
        assert!(
            seed_now
                .as_ref()
                .and_then(|s| s.uid())
                .is_some_and(|u| u == seed_uid),
            "the pre-existing discovered row must be UNTOUCHED by the policy cascade (same uid) \
             throughout the drain"
        );
        let children = config_children(&backups, POLICY).await;
        let policy_gone = policies
            .get_opt(POLICY)
            .await
            .expect("get policy")
            .is_none();
        if children.is_empty() && policy_gone {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the policy cascade must drain every config-labeled child and RELEASE the policy \
             finalizer; still {} child(ren), policy_gone={policy_gone}",
            children.len()
        );
        tokio::time::sleep(poll_interval()).await;
    }

    // Each vanished child fired a `SnapshotRetainedOnPolicyDelete` Warning.
    for name in &child_names {
        assert!(
            snapshot_warning_event_exists(
                &client,
                E2E_NAMESPACE,
                name,
                "SnapshotRetainedOnPolicyDelete"
            )
            .await,
            "cascade-retained snapshot {name} must get a SnapshotRetainedOnPolicyDelete Warning"
        );
    }

    // kopia UNCHANGED — the Retain cascade kept every snapshot.
    let kopia_after = observed_snapshot_count(
        &client,
        "e2e-polcasc-retain-verify-2",
        POLCASC_RETAIN_SUBPATH,
    )
    .await;
    assert_eq!(
        kopia_after, kopia_before,
        "a Retain-cascade policy delete MUST NOT touch kopia data; before={kopia_before} after={kopia_after}"
    );

    // The retained kopia snapshots re-catalog as discovered rows (the child set + the
    // untouched seed row).
    wait_until(
        "the cascade-retained snapshots re-catalog as discovered rows",
        default_timeout(),
        poll_interval(),
        || {
            let backups = backups.clone();
            let repo_uid = repo_uid.clone();
            let want = child_names.len() as i64 + 1;
            async move {
                let rows = repo_discovered_rows(&backups, &repo_uid).await;
                Ok((rows.len() as i64 >= want).then_some(()))
            }
        },
    )
    .await
    .expect("the retained snapshots must re-materialize as discovered rows");
    // The pre-existing discovered row still endures (final check).
    assert!(
        backups
            .get_opt(&seed_disc_name)
            .await
            .expect("get seed row")
            .and_then(|s| s.uid())
            .is_some_and(|u| u == seed_uid),
        "the pre-existing discovered row must survive the whole cascade untouched"
    );

    // Cleanup: discovered rows are forced-Retain; remove Snapshot CRs before the repo.
    for r in repo_discovered_rows(&backups, &repo_uid).await {
        let _ = backups
            .delete(&r.name_any(), &DeleteParams::default())
            .await;
    }
    let _ = schedules.delete(SCHED, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}
