//! Deleting a `SnapshotSchedule`: the default cascade leaves kopia intact and re-catalogs.

use super::*;

// --- Scenario 1: schedule-cascade guard (the incident's regression guard) -----

const CASCADE_SUBPATH: &str = "massdel-cascade";

/// THE INCIDENT'S REGRESSION GUARD. A `SnapshotSchedule` produces several `Snapshot`
/// CRs (deletionPolicy `Delete`, stamped `onScheduleDelete: Retain` — the safe
/// default). Deleting the schedule GC-cascades those CRs; the finalizer MUST keep the
/// kopia snapshots (the incident deleted them). We assert the discriminating
/// mid-states the fix encodes — NO delete Jobs (b) and an UNCHANGED kopia count (c) —
/// because the pre-M4a counterfactual (which would have launched delete Jobs and
/// destroyed the snapshots) can't be run in CI. Also: the CRs drain (a), each fires a
/// `SnapshotRetainedOnScheduleDelete` Warning (d), and the catalog rediscovers the
/// retained snapshots as forced-Retain `origin: discovered` rows (e).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn schedule_cascade_delete_leaves_kopia_intact_and_recatalogs() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, CASCADE_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-massdel-cascade-repo";
    const POLICY: &str = "e2e-massdel-cascade-pol";
    const SCHED: &str = "e2e-massdel-cascade-sched";

    // A fast catalog refresh so rediscovery (assertion e) doesn't wait an hour;
    // maintenance off to cut Job churn. No deletionProtection — the cascade guard is
    // owner-driven and orthogonal to the breaker (retained deletions don't count).
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                CASCADE_SUBPATH,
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

    // Produced snapshots default to deletionPolicy Delete (so the guard's
    // Retain-over-Delete downgrade is what fires); generous retention so no slot is
    // GFS-pruned mid-run.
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
        .expect("create SnapshotPolicy");

    schedules
        .create(
            &PostParams::default(),
            &cr::<SnapshotSchedule>(schedule_json(SCHED, POLICY, "* * * * *")),
        )
        .await
        .expect("create SnapshotSchedule");

    let sched_selector = format!("{SCHEDULE_LABEL}={SCHED}");
    let succeeded_produced = || async {
        let list = backups
            .list(&ListParams::default().labels(&sched_selector))
            .await?;
        let ready: Vec<Snapshot> = list
            .items
            .into_iter()
            .filter(|b| {
                let v = serde_json::to_value(b).unwrap_or_default();
                v.pointer("/status/phase").and_then(|p| p.as_str()) == Some("Succeeded")
                    && v.pointer("/status/snapshot/kopiaSnapshotID")
                        .and_then(|s| s.as_str())
                        .is_some_and(|s| !s.is_empty())
            })
            .collect();
        anyhow::Ok(ready)
    };

    // >=2 produced Snapshots reach Succeeded with real kopia ids.
    wait_until(
        "schedule produces >=2 Succeeded snapshots with kopia ids",
        default_timeout(),
        poll_interval(),
        || async {
            let ready = succeeded_produced()
                .await
                .map_err(|e| kube::Error::Service(e.into()))?;
            Ok((ready.len() >= 2).then_some(()))
        },
    )
    .await
    .expect("the schedule should produce >=2 Succeeded snapshots");

    // Suspend so the produced set stops growing, then let any in-flight run settle so
    // the recorded set + kopia count are stable across the cascade.
    schedules
        .patch(
            SCHED,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "schedule": { "suspend": true } } })),
        )
        .await
        .expect("suspend schedule to freeze the produced set");
    tokio::time::sleep(Duration::from_secs(12)).await;

    let produced = succeeded_produced().await.expect("list produced snapshots");
    let produced_names: Vec<String> = produced.iter().map(|b| b.name_any()).collect();
    assert!(
        produced_names.len() >= 2,
        "need >=2 produced snapshots to prove a MASS cascade retains all; got {produced_names:?}"
    );
    // The discriminating shape the incident deleted: deletionPolicy Delete AND the
    // safe-default onScheduleDelete Retain stamped at creation.
    for b in &produced {
        let v = serde_json::to_value(b).unwrap_or_default();
        assert_eq!(
            v.pointer("/spec/deletionPolicy").and_then(|x| x.as_str()),
            Some("Delete"),
            "a produced scheduled snapshot must default to deletionPolicy Delete: {v}"
        );
        assert_eq!(
            v.pointer("/spec/onScheduleDelete").and_then(|x| x.as_str()),
            Some("Retain"),
            "a produced scheduled snapshot must be stamped onScheduleDelete Retain: {v}"
        );
    }

    let kopia_before =
        observed_snapshot_count(&client, "e2e-massdel-cascade-verify-1", CASCADE_SUBPATH).await;
    assert!(
        kopia_before >= 2,
        "kopia should hold >=2 snapshots before the cascade, got {kopia_before}"
    );

    // THE INCIDENT: delete the SnapshotSchedule. Kubernetes GC cascade-deletes the
    // produced Snapshot CRs; each finalizer must RETAIN (not delete) its kopia
    // snapshot because onScheduleDelete is the safe-default Retain.
    schedules
        .delete(SCHED, &DeleteParams::default())
        .await
        .expect("delete the SnapshotSchedule (the incident's trigger)");

    // (a) all produced CRs drain AND (b) ZERO delete Jobs are ever created for them.
    // A `{name}-delete` Job's lifetime is bounded by its CR's, so polling both in
    // lockstep across the whole drain window would catch any delete Job a pre-M4a
    // operator launched — the fingerprint of the fix. (We can't run the pre-M4a
    // counterfactual in CI; these mid-states encode it. — brief §1.)
    let drain_deadline = Instant::now() + Duration::from_secs(240);
    loop {
        for name in &produced_names {
            if jobs
                .get_opt(&format!("{name}-delete"))
                .await
                .expect("get delete Job")
                .is_some()
            {
                panic!(
                    "a `{name}-delete` Job was created for a cascade-RETAINED snapshot — this is \
                     the pre-M4a mass-deletion regression (the schedule delete would destroy the \
                     kopia snapshots)"
                );
            }
        }
        let remaining = backups
            .list(&ListParams::default().labels(&sched_selector))
            .await
            .expect("list produced snapshots")
            .items;
        if remaining.is_empty() {
            break;
        }
        assert!(
            Instant::now() < drain_deadline,
            "produced Snapshot CRs did not drain after the schedule delete: {:?}",
            remaining.iter().map(|b| b.name_any()).collect::<Vec<_>>()
        );
        tokio::time::sleep(poll_interval()).await;
    }

    // (c) kopia-side snapshot count UNCHANGED — the cascade retained everything.
    let kopia_after =
        observed_snapshot_count(&client, "e2e-massdel-cascade-verify-2", CASCADE_SUBPATH).await;
    assert_eq!(
        kopia_after, kopia_before,
        "kopia snapshot count MUST be unchanged by a Retain-cascade schedule delete \
         (the incident's data loss); before={kopia_before} after={kopia_after}"
    );

    // (d) each vanished CR got a `SnapshotRetainedOnScheduleDelete` Warning event.
    for name in &produced_names {
        assert!(
            snapshot_warning_event_exists(
                &client,
                E2E_NAMESPACE,
                name,
                "SnapshotRetainedOnScheduleDelete"
            )
            .await,
            "cascade-retained snapshot {name} must get a SnapshotRetainedOnScheduleDelete Warning"
        );
    }

    // (e) within the catalog interval, the retained kopia snapshots re-materialize
    // as Snapshot CRs keyed to THIS repo's uid. Since policy-cascade auto-adoption
    // (#210/#272) the END state depends on whether a matching policy still exists —
    // and here the POLICY deliberately survives the schedule cascade, so the
    // rediscovered rows are auto-adopted straight back to it (`origin: adopted`,
    // spec re-derived from the policy) — often fast enough that the interim
    // `discovered` row is never observable from a 3s poll. Accept BOTH states:
    // a row still `discovered` must be forced Retain; an `adopted` row must
    // reference the policy and carry its defaultDeletionPolicy (adoption hands
    // the lifecycle back to the policy — deliberately NOT forced Retain).
    let repo_uid = repos
        .get(REPO)
        .await
        .expect("get Repository")
        .uid()
        .expect("Repository uid");
    fn catalog_origin(row: &Snapshot) -> String {
        row.metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(ORIGIN_LABEL))
            .cloned()
            .unwrap_or_default()
    }
    let uid_selector = format!("{REPOSITORY_UID_LABEL}={repo_uid}");
    let rematerialized = wait_until(
        "catalog re-materializes the retained kopia snapshots (discovered or adopted)",
        default_timeout(),
        poll_interval(),
        || async {
            let rows: Vec<Snapshot> = backups
                .list(&ListParams::default().labels(&uid_selector))
                .await?
                .items
                .into_iter()
                .filter(|r| matches!(catalog_origin(r).as_str(), "discovered" | "adopted"))
                .collect();
            Ok((rows.len() as i64 >= kopia_before).then_some(rows))
        },
    )
    .await
    .expect("the retained kopia snapshots must re-materialize as discovered/adopted CRs");
    for row in &rematerialized {
        let v = serde_json::to_value(row).unwrap_or_default();
        match catalog_origin(row).as_str() {
            "discovered" => assert_eq!(
                v.pointer("/spec/deletionPolicy").and_then(|x| x.as_str()),
                Some("Retain"),
                "a not-yet-adopted rediscovered snapshot must be FORCED Retain: {v}"
            ),
            "adopted" => {
                assert_eq!(
                    v.pointer("/spec/policyRef/name").and_then(|x| x.as_str()),
                    Some(POLICY),
                    "an adopted row must reference the surviving policy: {v}"
                );
                assert_eq!(
                    v.pointer("/spec/deletionPolicy").and_then(|x| x.as_str()),
                    Some("Delete"),
                    "an adopted row carries the policy's defaultDeletionPolicy: {v}"
                );
            }
            other => panic!("unexpected catalog origin label {other:?}: {v}"),
        }
    }

    // Cleanup: remove the catalog CRs BEFORE the Repository (the finalizer needs
    // it). Deleting an adopted row (deletionPolicy Delete) deletes its kopia
    // snapshot — fine at teardown, the scenario-scoped repo goes next; the wave
    // stays under the breaker threshold.
    for row in &rematerialized {
        let _ = backups
            .delete(&row.name_any(), &DeleteParams::default())
            .await;
    }
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    // Best-effort: let the catalog CRs' finalizers release before the repo goes.
    let _ = wait_until(
        "catalog CRs drain before repo teardown",
        Duration::from_secs(60),
        poll_interval(),
        || async {
            let rows = backups
                .list(&ListParams::default().labels(&uid_selector))
                .await?
                .items
                .into_iter()
                .filter(|r| matches!(catalog_origin(r).as_str(), "discovered" | "adopted"))
                .count();
            Ok((rows == 0).then_some(()))
        },
    )
    .await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}
