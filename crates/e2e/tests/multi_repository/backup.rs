//! A multi-repository `SnapshotPolicy` backs up into every repository; hooks are refused.

use super::*;

/// The per-(policy, repository) verify single-flight labels — wire contracts
/// with the CONTROLLER crate (`VERIFY_LABEL` / `VERIFY_REPO_LABEL`), deliberate
/// literals here like `common::WORK_SPEC_ENV`: an accidental rename must fail
/// this suite.
const VERIFY_LABEL: &str = "kopiur.home-operations.com/verify";
const VERIFY_REPO_LABEL: &str = "kopiur.home-operations.com/verify-repo";
/// The schedule-provenance label a `SnapshotSchedule` stamps on its children.
const SCHEDULE_LABEL: &str = "kopiur.home-operations.com/schedule";

/// The flagship: one policy, two repositories, one schedule slot ⇒ TWO
/// children, each pinned, marked, succeeded, and landed in its OWN repository;
/// then the manual-mint admission rules and the per-repo verification fold.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn multi_repository_policy_backs_up_into_both_repos() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_A: &str = "e2e-mra";
    const REPO_B: &str = "e2e-mrb";
    const POLICY: &str = "e2e-mr-pol";
    const SCHED: &str = "e2e-mr-sched";

    ensure_ready_repo(&client, REPO_A, "mrepo-a").await;
    ensure_ready_repo(&client, REPO_B, "mrepo-b").await;
    let policies =
        ensure_multi_policy(&client, POLICY, REPO_A, REPO_B, serde_json::json!({})).await;

    // One slot (runOnCreate + never-firing cron) ⇒ exactly one fan-out wave.
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &schedules,
        &cr(one_shot_schedule_json(SCHED, POLICY)),
        "create one-shot SnapshotSchedule",
    )
    .await;

    // TWO children per slot — one per member repository.
    let children = wait_until(
        "the slot fans out into two Snapshot children",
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
    .expect("a 2-repository policy must mint exactly 2 children per slot");

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let mut ids_by_repo: BTreeMap<String, String> = BTreeMap::new();
    for child in &children {
        let name = child.name_any();
        // Name: the schedule base plus the `-repo-<rslug>-` fan-out marker
        // (rslug = the repository CR name; the trailing `-<h8>` keeps
        // marker-ambiguous tuples injective).
        assert!(
            name.starts_with(&format!("{SCHED}-")),
            "{name}: child name must be rooted at the schedule slot base"
        );
        let pin = pin_name(child);
        assert!(
            name.contains(&format!("-repo-{pin}-")),
            "{name}: child name must carry the -repo-<rslug>- marker for its pinned \
             repository {pin}"
        );
        // Pin: stamped NORMALIZED at mint — kind + name + an EXPLICIT namespace
        // (never elided for a same-namespace Repository ref).
        let v = serde_json::to_value(child).unwrap_or_default();
        assert_eq!(
            v.pointer("/spec/repository/kind").and_then(|x| x.as_str()),
            Some("Repository"),
            "{name}: {v}"
        );
        assert_eq!(
            v.pointer("/spec/repository/namespace")
                .and_then(|x| x.as_str()),
            Some(E2E_NAMESPACE),
            "{name}: the mint-time pin must be normalized (explicit namespace): {v}"
        );
        // Provenance labels: scheduled origin + the schedule's own label.
        assert_eq!(
            child.labels().get(ORIGIN_LABEL).map(String::as_str),
            Some("scheduled"),
            "{name}: fan-out children are origin=scheduled"
        );
        assert_eq!(
            child.labels().get(SCHEDULE_LABEL).map(String::as_str),
            Some(SCHED),
            "{name}: fan-out children carry the schedule label"
        );

        wait_phase(&backups, &name, "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("fan-out child {name} should Succeed: {e}"));
        let id = snapshot_kopia_id(&backups.get(&name).await.expect("get child"));
        assert!(!id.is_empty(), "{name}: a Succeeded child owns a kopia id");
        ids_by_repo.insert(pin, id);
    }
    // The two pins cover exactly the member set, with DISTINCT manifests.
    assert_eq!(
        ids_by_repo.keys().map(String::as_str).collect::<Vec<_>>(),
        vec![REPO_A, REPO_B],
        "the slot must pin one child to EACH member repository"
    );
    assert_eq!(
        ids_by_repo.values().collect::<BTreeSet<_>>().len(),
        2,
        "independent captures must yield distinct kopia manifests: {ids_by_repo:?}"
    );

    // Fan-out suppresses the single-child ref: the slot is recorded, but
    // `snapshotRef` (which could only name ONE of the two children) is not.
    let sched_status = status_json(&schedules, SCHED).await;
    assert!(
        sched_status
            .pointer("/lastSchedule/at")
            .and_then(|v| v.as_str())
            .is_some_and(|t| !t.is_empty()),
        "the fired slot must be recorded in status.lastSchedule.at: {sched_status}"
    );
    assert!(
        sched_status.pointer("/lastSchedule/snapshotRef").is_none(),
        "a fanned-out slot must NOT pin a single snapshotRef: {sched_status}"
    );

    // Policy multi-repo status surface: the print-column summary lists both
    // members, and `resolved.repositories` carries one per-repo identity per
    // member (the (repository, identity) pair is the unit of identity), with
    // the flat single-repo `resolved.identity` deliberately absent.
    let pol_status = wait_until(
        "policy status resolves both repositories",
        default_timeout(),
        poll_interval(),
        || {
            let policies = policies.clone();
            async move {
                let s = status_json(&policies, POLICY).await;
                let n = s
                    .pointer("/resolved/repositories")
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                Ok((n == 2).then_some(s))
            }
        },
    )
    .await
    .expect("status.resolved.repositories must gain one entry per member");
    let summary = pol_status
        .get("repositorySummary")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        summary.contains(REPO_A) && summary.contains(REPO_B),
        "status.repositorySummary must list both members, got {summary:?}"
    );
    let resolved_repos = pol_status
        .pointer("/resolved/repositories")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for entry in &resolved_repos {
        assert!(
            entry
                .pointer("/identity/username")
                .and_then(|v| v.as_str())
                .is_some_and(|u| !u.is_empty()),
            "each member must carry an identity resolved under ITS repository: {entry}"
        );
    }
    assert!(
        pol_status.pointer("/resolved/identity").is_none(),
        "a multi-repo policy has no flat resolved.identity (per-repo entries only): {pol_status}"
    );

    // kopia-side truth per repository: each isolated repo holds exactly its
    // own child's manifest.
    for (verifier, subpath) in [("e2e-mra-verify", "mrepo-a"), ("e2e-mrb-verify", "mrepo-b")] {
        let count = observed_snapshot_count(&client, verifier, subpath).await;
        assert_eq!(
            count, 1,
            "{subpath}: each member repository must hold exactly its own child's manifest"
        );
    }

    // --- Manual mint (the unpinned-child rule; `kubectl kopiur snapshot now`
    // --- is the CLI face of the same contract, asserted here at the CR level).
    // Unpinned manual child of a multi-repo policy ⇒ webhook-refused.
    let err = backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-mr-manual-unpinned",
                POLICY,
                serde_json::json!({}),
            )),
        )
        .await
        .expect_err("an UNPINNED manual Snapshot against a multi-repo policy must be refused");
    assert_admission_denied(&err, "has no spec.repository", "unpinned manual mint");

    // A pin outside the member set ⇒ refused too (the typo guard).
    let err = backups
        .create(
            &PostParams::default(),
            &pinned_snapshot_json(
                "e2e-mr-manual-ghost",
                POLICY,
                "e2e-mr-ghost",
                serde_json::json!({}),
            ),
        )
        .await
        .expect_err("a NON-MEMBER pin must be refused");
    assert_admission_denied(&err, "does not list it", "non-member manual pin");

    // A member pin ⇒ admitted, and it really lands in that member's repo.
    const MANUAL: &str = "e2e-mr-manual-a";
    create_idempotent(
        &backups,
        &pinned_snapshot_json(MANUAL, POLICY, REPO_A, serde_json::json!({})),
        "create pinned manual Snapshot",
    )
    .await;
    wait_phase(&backups, MANUAL, "Succeeded")
        .await
        .expect("a member-pinned manual Snapshot must Succeed");
    let count = observed_snapshot_count(&client, "e2e-mra-verify2", "mrepo-a").await;
    assert_eq!(
        count, 2,
        "the manual pinned run must add a manifest to repository A (and only A)"
    );
    let count = observed_snapshot_count(&client, "e2e-mrb-verify2", "mrepo-b").await;
    assert_eq!(count, 1, "repository B must be untouched by the manual run");

    // --- Per-repo verification: opt-in (no default tier), so enable an
    // --- every-minute quick verify and prove the per-repo machinery.
    policies
        .patch(
            POLICY,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "verification": {
                    "quick": { "schedule": { "cron": "* * * * *" } },
                    "successExpr": "stats.errors == 0"
                } }
            })),
        )
        .await
        .expect("patch quick verification onto the policy");

    // `status.verification` gains one entry PER member (normalized repository
    // ref + its own lastVerified), and the flat `lastVerified` is the MIN fold
    // — present only once EVERY member verified.
    let verified = wait_until(
        "both members gain a per-repo verification entry",
        default_timeout(),
        poll_interval(),
        || {
            let policies = policies.clone();
            async move {
                let s = status_json(&policies, POLICY).await;
                let entries = s
                    .get("verification")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let all_stamped = entries.len() == 2
                    && entries.iter().all(|e| {
                        e.get("lastVerified")
                            .and_then(|v| v.as_str())
                            .is_some_and(|t| !t.is_empty())
                    });
                Ok(all_stamped.then_some(s))
            }
        },
    )
    .await
    .expect("per-repo verify runs must stamp one verification entry per member");
    let entries = verified
        .get("verification")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let entry_repos: BTreeSet<&str> = entries
        .iter()
        .filter_map(|e| e.pointer("/repository/name").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(
        entry_repos,
        BTreeSet::from([REPO_A, REPO_B]),
        "verification entries must be keyed by the member repositories: {entries:?}"
    );
    for e in &entries {
        assert_eq!(
            e.pointer("/repository/namespace").and_then(|v| v.as_str()),
            Some(E2E_NAMESPACE),
            "verification entries carry the NORMALIZED repository ref: {e}"
        );
    }
    assert!(
        verified
            .get("lastVerified")
            .and_then(|v| v.as_str())
            .is_some_and(|t| !t.is_empty()),
        "the flat lastVerified (MIN across members) must be stamped once both verified: \
         {verified}"
    );

    // The verify Jobs themselves are per-repo: distinct `-<r6>-` name segments
    // and distinct per-repo single-flight label values. ACCUMULATED over polls
    // (a finished slot's Job can be TTL-reaped between listings; the
    // every-minute cron keeps minting fresh ones), so a momentary one-repo
    // listing cannot flake this.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let verify_selector = format!("app.kubernetes.io/component=verify,{VERIFY_LABEL}={POLICY}");
    let deadline = std::time::Instant::now() + default_timeout();
    let mut repo_tags: BTreeSet<String> = BTreeSet::new();
    loop {
        for j in jobs
            .list(&ListParams::default().labels(&verify_selector))
            .await
            .expect("list verify Jobs")
            .items
        {
            let name = j.name_any();
            assert!(
                name.contains("-vfy-q-"),
                "verify Job {name} must be a quick-tier slot"
            );
            let tag = j
                .labels()
                .get(VERIFY_REPO_LABEL)
                .cloned()
                .unwrap_or_else(|| panic!("verify Job {name} must carry the per-repo label"));
            assert_eq!(
                tag.len(),
                6,
                "{name}: the repo tag is 6 hex chars, got {tag:?}"
            );
            assert!(
                name.contains(&format!("-vfy-q-{tag}-")),
                "{name}: the Job name embeds its own repo tag {tag}"
            );
            repo_tags.insert(tag);
        }
        if repo_tags.len() >= 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "verify Jobs must cover BOTH member repositories (2 distinct repo tags); \
             saw only {repo_tags:?}"
        );
        tokio::time::sleep(poll_interval()).await;
    }
    assert_eq!(
        repo_tags.len(),
        2,
        "a policy with two members runs exactly two per-repo verify streams: {repo_tags:?}"
    );

    // Quiet down: stop the every-minute verify before the shard's next test.
    let _ = policies
        .patch(
            POLICY,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "verification": null } })),
        )
        .await;
    let _ = schedules.delete(SCHED, &DeleteParams::default()).await;
}

/// `hooks` × `repositories` is an unsatisfiable consistency contract (the first
/// fan-out finisher would thaw while siblings still read) ⇒ refused at
/// admission, and the denial names the supported alternative:
/// single-repo policy + `SnapshotReplication`.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn multi_repository_policy_with_hooks_is_refused() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    // A pure spec rule: the referenced repositories need not exist.
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let err = policies
        .create(
            &PostParams::default(),
            &cr(multi_repo_policy_json(
                E2E_NAMESPACE,
                "e2e-mr-hooks-pol",
                &["e2e-mr-hooks-a", "e2e-mr-hooks-b"],
                serde_json::json!({
                    "hooks": { "beforeSnapshot": [ { "workloadExec": {
                        "podSelector": { "matchLabels": { "app": "e2e-mr-hooks" } },
                        "command": ["sh", "-c", "true"]
                    } } ] }
                }),
            )),
        )
        .await
        .expect_err("hooks + repositories must be refused at admission");
    assert_admission_denied(&err, "SnapshotReplication", "hooks x repositories policy");
}
