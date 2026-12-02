//! SnapshotSchedule policy selectors: timezone ambiguity, referent watch and fan-out.

use super::*;

/// A `policySelector` schedule with NO `spec.schedule.timezone` fans out to
/// policies whose repositories DISAGREE on `scheduleDefaults.timezone` — pure
/// logic in `kopiur_api::common::effective_timezone` (GitHub #174 item 3):
/// resolution degrades to UTC and the schedule reports
/// `TimezoneDefaultAmbiguous=True`. Then patching one repository so both agree —
/// WITHOUT touching the SnapshotSchedule object — proves the Repository→schedules
/// referent watch (`crates/controller/src/lib.rs`, `watch::repository_to_schedules`)
/// fires promptly: the pinned `status.nextSchedule` recomputes into the
/// now-agreed zone and the ambiguity condition clears.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn schedule_policy_selector_timezone_ambiguity_and_referent_watch() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Two repositories whose scheduleDefaults disagree.
    let mut repo_a = repository_json("e2e-tzamb-repo-a");
    repo_a["spec"]["scheduleDefaults"] = serde_json::json!({ "timezone": "Pacific/Kiritimati" });
    repos
        .create(&PostParams::default(), &cr(repo_a))
        .await
        .expect("create repo a");
    let mut repo_b = repository_json("e2e-tzamb-repo-b");
    repo_b["spec"]["scheduleDefaults"] = serde_json::json!({ "timezone": "America/New_York" });
    repos
        .create(&PostParams::default(), &cr(repo_b))
        .await
        .expect("create repo b");

    // Two policies, one per repo, sharing a label the schedule's policySelector targets.
    let mut cfg_a = snapshot_policy_json(
        E2E_NAMESPACE,
        "e2e-tzamb-cfg-a",
        "Repository",
        "e2e-tzamb-repo-a",
        serde_json::json!({}),
    );
    cfg_a["metadata"]["labels"] = serde_json::json!({ "tzband": "amb" });
    configs
        .create(&PostParams::default(), &cr(cfg_a))
        .await
        .expect("create cfg a");
    let mut cfg_b = snapshot_policy_json(
        E2E_NAMESPACE,
        "e2e-tzamb-cfg-b",
        "Repository",
        "e2e-tzamb-repo-b",
        serde_json::json!({}),
    );
    cfg_b["metadata"]["labels"] = serde_json::json!({ "tzband": "amb" });
    configs
        .create(&PostParams::default(), &cr(cfg_b))
        .await
        .expect("create cfg b");

    // No spec.schedule.timezone → must inherit from the matched policies' repos.
    let sched = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": "e2e-tzamb-sched", "namespace": E2E_NAMESPACE },
        "spec": {
            "policySelector": { "matchLabels": { "tzband": "amb" } },
            "schedule": { "cron": "0 3 * * *" }
        }
    });
    schedules
        .create(&PostParams::default(), &cr::<SnapshotSchedule>(sched))
        .await
        .expect("create SnapshotSchedule");

    // 1. Disagreement degrades resolution to UTC, pinned and recorded as such.
    wait_until(
        "nextSchedule pins UTC while the matched repos disagree",
        default_timeout(),
        poll_interval(),
        || async {
            let s = schedules.get("e2e-tzamb-sched").await?;
            let tz = s
                .status
                .and_then(|st| st.next_schedule)
                .and_then(|n| n.timezone);
            Ok((tz.as_deref() == Some("UTC")).then_some(()))
        },
    )
    .await
    .expect("schedule must pin UTC when matched repos' timezone defaults disagree");

    // ...and the ambiguity condition is raised.
    wait_condition(
        &schedules,
        "e2e-tzamb-sched",
        "TimezoneDefaultAmbiguous",
        "True",
    )
    .await
    .expect("disagreeing repo defaults must raise TimezoneDefaultAmbiguous=True");

    // 2. Patch repo_b to agree with repo_a — WITHOUT touching the schedule object.
    let patch =
        serde_json::json!({ "spec": { "scheduleDefaults": { "timezone": "Pacific/Kiritimati" } } });
    repos
        .patch(
            "e2e-tzamb-repo-b",
            &PatchParams::default(),
            &Patch::Merge(&patch),
        )
        .await
        .expect("patch repo b to agree with repo a");

    // The Repository→schedules referent watch must promptly re-reconcile the
    // schedule and recompute its stale pinned slot into the now-agreed zone. No
    // sleeps: `wait_until`'s poll budget already covers a slow kind node, and a
    // working referent watch resolves this in seconds, not a full requeue cycle.
    wait_until(
        "nextSchedule recomputes into the now-agreed timezone",
        default_timeout(),
        poll_interval(),
        || async {
            let s = schedules.get("e2e-tzamb-sched").await?;
            let tz = s
                .status
                .and_then(|st| st.next_schedule)
                .and_then(|n| n.timezone);
            Ok((tz.as_deref() == Some("Pacific/Kiritimati")).then_some(()))
        },
    )
    .await
    .expect("referent watch must recompute the pinned slot once the repos agree");

    // ...and the ambiguity condition clears.
    wait_condition(
        &schedules,
        "e2e-tzamb-sched",
        "TimezoneDefaultAmbiguous",
        "False",
    )
    .await
    .expect("agreement must clear TimezoneDefaultAmbiguous");
}

/// `policySelector` fan-out (ADR-0005 §10): one schedule firing creates exactly
/// one Snapshot per MATCHING, non-suspended SnapshotPolicy — and nothing for the
/// non-matching or suspended ones. A broken selector fails silently in
/// production (no Snapshots, no errors), which is why this needs e2e coverage.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn schedule_policy_selector_fans_out_to_matching_policies() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let _ = repos
        .create(&PostParams::default(), &cr(repository_json("e2e-repo")))
        .await;
    wait_phase(&repos, "e2e-repo", "Ready")
        .await
        .expect("Repository should reach Ready");

    // Four policies: two matching, one non-matching, one matching-but-suspended.
    let policy = |name: &str, tier: &str, suspend: bool| {
        let mut cfg = snapshot_policy_json(
            E2E_NAMESPACE,
            name,
            "Repository",
            "e2e-repo",
            serde_json::json!({}),
        );
        cfg["metadata"]["labels"] = serde_json::json!({ "tier": tier });
        if suspend {
            cfg["spec"]["suspend"] = serde_json::json!(true);
        }
        cfg
    };
    for (name, tier, suspend) in [
        ("e2e-fan-a", "critical", false),
        ("e2e-fan-b", "critical", false),
        ("e2e-fan-c", "bulk", false),
        ("e2e-fan-d", "critical", true),
    ] {
        let _ = configs
            .create(&PostParams::default(), &cr(policy(name, tier, suspend)))
            .await;
    }

    // Yearly cron + runOnCreate ⇒ exactly ONE immediate fire during the test.
    let sched = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": "e2e-fan-sched", "namespace": E2E_NAMESPACE },
        "spec": {
            "policySelector": { "matchLabels": { "tier": "critical" } },
            "schedule": { "cron": "0 0 1 1 *", "runOnCreate": true }
        }
    });
    schedules
        .create(&PostParams::default(), &cr::<SnapshotSchedule>(sched))
        .await
        .expect("create fan-out SnapshotSchedule");

    // Exactly the two matching, non-suspended policies get a Snapshot.
    let fan_snapshots = || async {
        let list = backups
            .list(
                &kube::api::ListParams::default()
                    .labels("kopiur.home-operations.com/schedule=e2e-fan-sched"),
            )
            .await?;
        anyhow::Ok(list.items)
    };
    wait_until(
        "fan-out creates the two matching Snapshots",
        default_timeout(),
        poll_interval(),
        || async {
            let items = fan_snapshots()
                .await
                .map_err(|e| kube::Error::Service(e.into()))?;
            Ok((items.len() == 2).then_some(()))
        },
    )
    .await
    .expect("policySelector must fan out to the matching policies");
    // A grace window: still exactly 2 (no fan-out to the bulk/suspended ones,
    // no duplicate fire).
    tokio::time::sleep(Duration::from_secs(20)).await;
    let items = fan_snapshots().await.expect("list fan-out snapshots");
    assert_eq!(
        items.len(),
        2,
        "exactly the two matching, non-suspended policies fan out; got {:?}",
        items.iter().map(|b| b.name_any()).collect::<Vec<_>>()
    );

    let mut targeted: Vec<String> = items
        .iter()
        .filter_map(|b| b.spec.policy_ref.as_ref().map(|p| p.name.clone()))
        .collect();
    targeted.sort();
    assert_eq!(
        targeted,
        ["e2e-fan-a", "e2e-fan-b"],
        "each fan-out Snapshot must reference its own matching policy"
    );
    for b in &items {
        assert_eq!(
            b.labels()
                .get("kopiur.home-operations.com/origin")
                .map(String::as_str),
            Some("scheduled"),
            "fan-out snapshots carry origin=scheduled"
        );
        assert!(
            b.owner_references()
                .iter()
                .any(|o| o.kind == "SnapshotSchedule" && o.name == "e2e-fan-sched"),
            "fan-out snapshots are owned by the schedule"
        );
        assert!(
            b.name_any().starts_with("e2e-fan-sched-e2e-fan-"),
            "fan-out names are per-policy ({})",
            b.name_any()
        );
    }
    // The fan-out refs resolve: both reach Succeeded (a real backup each).
    for b in &items {
        wait_phase(&backups, &b.name_any(), "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("fan-out snapshot {} should succeed: {e}", b.name_any()));
    }

    // Cleanup: delete the schedule (owner GC reaps its snapshots) + policies.
    let _ = schedules
        .delete("e2e-fan-sched", &DeleteParams::default())
        .await;
    for name in ["e2e-fan-a", "e2e-fan-b", "e2e-fan-c", "e2e-fan-d"] {
        let _ = configs.delete(name, &DeleteParams::default()).await;
    }
}
