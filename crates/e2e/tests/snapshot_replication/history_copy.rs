//! `SnapshotReplication` copies history between filesystem repositories.

use super::*;

/// A repository's `origin: discovered` catalog rows (the dedup labels the
/// catalog scan stamps) — same helper shape as tests/adoption.rs.
async fn discovered_rows(client: &Client, ns: &str, repo_uid: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), ns);
    let selector = format!("{ORIGIN_LABEL}=discovered,{REPOSITORY_UID_LABEL}={repo_uid}");
    api.list(&ListParams::default().labels(&selector))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// The flagship scenario: full-history fs→fs replication between two
/// repositories with DIFFERENT passwords.
///
/// 1. Source repo (`srepl-src`) + policy + TWO Snapshots (two runs — the
///    default path writes a distinct manifest per run, pinned by
///    tests/unchanged_snapshot.rs).
/// 2. Destination repo (`srepl-dst`) with its OWN password Secret — reaching a
///    successful run therefore proves the dest password reached the mover via
///    `KOPIUR_DEST_KOPIA_PASSWORD` and the persisted-source-password probe held
///    (the two-password `kopia snapshot migrate` contract).
/// 3. The mover Job's inline work-spec env carries
///    `/operation/snapshotReplicate` with the resolved destination and every
///    optional knob elided at its default — the controller↔mover seam.
/// 4. Copies materialize as `origin: replicated` Snapshot CRs with the
///    labels-at-birth set, the `spec.repository` destination pin,
///    `deletionPolicy: Delete`, `phase: Succeeded`, and `status.copiedFrom`
///    lineage back to the exact source manifests.
/// 5. Catalog-no-dup: a forced dest catalog refresh must NOT re-materialize the
///    copies as `discovered` rows (the label-arm suppression).
/// 6. Idempotent second run: `snapshotsCopied == 0`, `alreadyPresent == 2`.
/// 7. Destination really holds the data (independent verifier connect).
/// 8. Leak/maintenance guards: no per-run work-spec ConfigMap (#224 class), and
///    no k8s maintenance Job ever ran for the destination repo. (kopia-side
///    auto-maintenance suppression — migrate's CLI would run it, kopiur passes
///    `--no-auto-maintenance` — is in-process and invisible to Jobs; it is
///    pinned by the kopia-crate migrate integration tests.)
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn snapshot_replication_copies_history_between_filesystem_repos() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_SRC: &str = "e2e-srepl-src";
    const POLICY: &str = "e2e-srepl-pol";
    const B1: &str = "e2e-srepl-b1";
    const B2: &str = "e2e-srepl-b2";
    const REPO_DST: &str = "e2e-srepl-dst";
    const REPL: &str = "e2e-srepl";
    const DST_SECRET: &str = "kopia-srepl-dst-creds";
    // DIFFERENT from consts::KOPIA_PASSWORD — the whole point of this fixture.
    const DST_PASSWORD: &str = "e2e-srepl-dest-password-456";

    // 1. Source history: seed (repo + policy + snapshot 1), then a second
    //    distinct backup under the same policy.
    //
    //    The source repository is created HERE rather than by `ensure_seed` (which
    //    is idempotent and will find it present) so it can carry its own
    //    `moverDefaults.throttle` — the base layer the per-CR override below has to
    //    merge over. Caps are deliberately GENEROUS (100 MiB/s, 10k ops/s): the
    //    point is to prove the limits reach kopia on both connections, and a low
    //    byte cap is far more punitive than nominal on a small-object cold-cache
    //    migrate (a 2 MB/s cap measured ~14s for 28 KiB), which would only make
    //    this scenario slow and flaky.
    ensure_repo(&client, "srepl-src").await;
    {
        let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        create_idempotent(
            &repos,
            &cr(repository_json(
                REPO_SRC,
                "srepl-src",
                serde_json::json!({
                    "moverDefaults": { "throttle": {
                        "downloadBytesPerSecond": 104857600,
                        "readOpsPerSecond": 10000
                    } }
                }),
            )),
            "create source Repository with moverDefaults.throttle",
        )
        .await;
    }
    ensure_seed(&client, REPO_SRC, POLICY, B1, "srepl-src").await;
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            B2,
            POLICY,
            serde_json::json!({}),
        )),
        "create second source Snapshot",
    )
    .await;
    wait_phase(&backups, B2, "Succeeded")
        .await
        .expect("second source Snapshot should Succeed");
    let src_ids: BTreeSet<String> = {
        let mut ids = BTreeSet::new();
        for b in [B1, B2] {
            let id = kopia_id(&backups.get(b).await.expect("get source Snapshot"));
            assert!(!id.is_empty(), "source Snapshot {b} must own a kopia id");
            ids.insert(id);
        }
        assert_eq!(ids.len(), 2, "two runs must yield two DISTINCT manifests");
        ids
    };

    // 2. Destination repo with its OWN password Secret. Managed maintenance is
    //    DISABLED outright: a cron pin cannot make the guard below flake-free,
    //    because the scheduling kernel anchors a never-run Maintenance CR at
    //    now-365d — the FIRST slot of any cron is always immediately due, so a
    //    "Jan-1-only" schedule still fires once right after the repo comes up
    //    (observed in-cluster as `<repo>-f-1767225600`). With maintenance off,
    //    any maintenance Job for the dest could only come from the
    //    replication path — the exact thing the guard exists to catch.
    {
        use kopiur_e2e::apply::{Fixture, apply_all};
        use kopiur_e2e::builders;
        let fixtures: Vec<Fixture> = vec![
            builders::opaque_secret(
                E2E_NAMESPACE,
                DST_SECRET,
                &[("KOPIA_PASSWORD", DST_PASSWORD)],
            )
            .into(),
        ];
        apply_all(&client, &fixtures)
            .await
            .expect("provision the destination-password Secret");
    }
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    ensure_dest_repo(
        &client,
        REPO_DST,
        "srepl-dst",
        DST_SECRET,
        serde_json::json!({
            "maintenance": { "enabled": false },
            // The DESTINATION's own defaults — a separate repository, so a
            // separate throttle layer (kopia's limits are per connection).
            "moverDefaults": { "throttle": {
                "uploadBytesPerSecond": 104857600,
                "writeOpsPerSecond": 10000
            } }
        }),
    )
    .await;

    // 3. The replication: full history (no selection), pruning default (none),
    //    an every-minute cron (no jitter) so runs happen promptly.
    let repls: Api<SnapshotReplication> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repls,
        &cr(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotReplication",
            "metadata": { "name": REPL, "namespace": E2E_NAMESPACE },
            "spec": {
                "sourceRef": { "kind": "Repository", "name": REPO_SRC },
                "destinationRef": { "kind": "Repository", "name": REPO_DST },
                "schedule": { "cron": "* * * * *" },
                // Per-CR, per-side overrides (#374). Each side sets ONE knob, so
                // the merged block must also carry the knob that side's
                // repository defaulted — the field-wise merge, end to end.
                "migrate": { "throttle": {
                    "source": { "downloadBytesPerSecond": 209715200 },
                    "destination": { "uploadBytesPerSecond": 209715200 }
                } }
            }
        })),
        "create SnapshotReplication",
    )
    .await;
    // The CRD must actually carry the new fields — an apiserver whose CRD schema
    // predates them PRUNES them silently, which is the exact #374 symptom this
    // whole change is about. Read it back before asserting on downstream effects.
    {
        let live = serde_json::to_value(repls.get(REPL).await.expect("get SnapshotReplication"))
            .unwrap_or_default();
        assert_eq!(
            live.pointer("/spec/migrate/throttle/source/downloadBytesPerSecond")
                .and_then(|v| v.as_u64()),
            Some(209715200),
            "spec.migrate.throttle survived admission (a pruned field means a stale CRD): {live}"
        );
        assert_eq!(
            live.pointer("/spec/migrate/throttle/destination/uploadBytesPerSecond")
                .and_then(|v| v.as_u64()),
            Some(209715200),
            "{live}"
        );
    }

    // The per-slot mover Job's inline work-spec env is the controller↔mover
    // contract seam (mirrors the replication.rs #216 guard): the operation must
    // be snapshotReplicate, carry the RESOLVED destination, and elide every
    // optional knob left at its default.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let selector = srepl_job_selector(REPL);
    let job = wait_until(
        "a snapshot-replication mover Job is created",
        default_timeout(),
        poll_interval(),
        || async {
            let list = jobs.list(&ListParams::default().labels(&selector)).await?;
            Ok(list.items.into_iter().next())
        },
    )
    .await
    .expect("a snapshot-replication mover Job should be created");
    let spec = work_spec_json_from_job(&job);
    let op = spec
        .pointer("/operation/snapshotReplicate")
        .unwrap_or_else(|| panic!("work spec must carry operation.snapshotReplicate: {spec}"));
    assert_eq!(
        op.pointer("/destinationRepository/kind")
            .and_then(|v| v.as_str()),
        Some("Repository"),
        "op: {op}"
    );
    assert_eq!(
        op.pointer("/destinationRepository/name")
            .and_then(|v| v.as_str()),
        Some(REPO_DST),
        "op: {op}"
    );
    assert!(
        op.pointer("/destinationRepository/uid")
            .and_then(|v| v.as_str())
            .is_some_and(|u| !u.is_empty()),
        "the resolved destination uid rides the wire (copy-CR label input): {op}"
    );
    assert_eq!(
        op.pointer("/sourceRepository/name")
            .and_then(|v| v.as_str()),
        Some(REPO_SRC),
        "op: {op}"
    );
    assert!(
        op.get("destination").is_some(),
        "the destination backend connect block must ride the wire: {op}"
    );
    // Defaults are ELIDED on the wire (serde skip_serializing_if) — an
    // unexpected key here means a default silently changed shape.
    for absent in [
        "include",
        "exclude",
        "latestOnly",
        "parallel",
        "policies",
        "pruning",
    ] {
        assert!(
            op.get(absent).is_none(),
            "unset knob {absent} must be elided from the wire: {op}"
        );
    }
    // Both merged throttle blocks ride the wire, one per connection: the SOURCE
    // side on the work spec's own `throttle`, the DESTINATION side on the op's
    // `destinationThrottle`. Each must show the CR's override AND the knob its
    // own repository defaulted — and NOT the other repository's knobs, which is
    // how a crossed-sides merge would show up.
    let src_throttle = spec
        .get("throttle")
        .unwrap_or_else(|| panic!("work spec must carry the merged SOURCE throttle: {spec}"));
    assert_eq!(
        src_throttle
            .get("downloadBytesPerSecond")
            .and_then(|v| v.as_u64()),
        Some(209715200),
        "the CR's source override wins: {src_throttle}"
    );
    assert_eq!(
        src_throttle
            .get("readOpsPerSecond")
            .and_then(|v| v.as_u64()),
        Some(10000),
        "the SOURCE repo's moverDefaults knob survives the partial override: {src_throttle}"
    );
    assert!(
        src_throttle.get("uploadBytesPerSecond").is_none(),
        "the DESTINATION repo's upload default must not cross into the source: {src_throttle}"
    );
    let dst_throttle = op
        .get("destinationThrottle")
        .unwrap_or_else(|| panic!("op must carry the merged DESTINATION throttle: {op}"));
    assert_eq!(
        dst_throttle
            .get("uploadBytesPerSecond")
            .and_then(|v| v.as_u64()),
        Some(209715200),
        "the CR's destination override wins: {dst_throttle}"
    );
    assert_eq!(
        dst_throttle
            .get("writeOpsPerSecond")
            .and_then(|v| v.as_u64()),
        Some(10000),
        "the DESTINATION repo's moverDefaults knob survives: {dst_throttle}"
    );
    assert!(
        dst_throttle.get("readOpsPerSecond").is_none(),
        "the SOURCE repo's readOps default must not cross into the destination: {dst_throttle}"
    );

    // 4. A run succeeds and records lastReplicated + the run counters. The
    //    counter assert tolerates an in-place nextest retry (copies may already
    //    exist): copied+alreadyPresent must cover BOTH source manifests either way.
    let s1 = wait_last_replicated(
        &repls,
        REPL,
        "SnapshotReplication records a successful run (status.lastReplicated)",
    )
    .await;
    let run1 = &s1["lastRun"];
    assert_eq!(
        run1.get("failed").and_then(|v| v.as_u64()),
        Some(0),
        "a clean run reports failed=0 (post-verify caught nothing): {s1}"
    );
    assert_eq!(
        run1.get("identitiesSelected").and_then(|v| v.as_u64()),
        Some(1),
        "the source holds exactly one identity: {s1}"
    );
    let copied = run1
        .get("snapshotsCopied")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let already = run1
        .get("alreadyPresent")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    assert_eq!(
        copied + already,
        2,
        "the run must account for both source snapshots (copied {copied} + alreadyPresent {already}): {s1}"
    );

    // 4b. #374 regression guard: a run that succeeded must ALSO have capped both
    //     of its connections. The srepl mover opens exactly TWO repositories —
    //     the source (read-only, under its own kopia config, the only cap
    //     `snapshot migrate` can honor on the read side) and the destination —
    //     and neither goes through the generic connect funnel, so each is its own
    //     chance to ship #374 again. The line is emitted once per APPLICATION and
    //     only after kopia accepted the limits, so two occurrences in ONE pod can
    //     only mean both connections were capped; counting per pod (not across
    //     pods) is what keeps deleting ONE of the two applications from staying
    //     green on a suite that runs several replication pods.
    kopiur_e2e::wait::wait_for_pod_log_times(
        &client,
        E2E_NAMESPACE,
        &selector,
        consts::THROTTLE_APPLIED_LOG,
        2,
    )
    .await
    .expect(
        "the snapshot-replication mover must cap BOTH the source and the destination \
         connection (#374); one occurrence means one side's throttle is gone",
    );

    // kstatus two-pass heal guard: the mover stamps the terminal status, the
    // controller heals Ready=True on a FOLLOW-UP reconcile — gate on the healed
    // condition like every sibling.
    wait_ready(&repls, REPL)
        .await
        .expect("a replication that recorded a successful run must heal kstatus Ready=True");

    // 5. Copy CRs: origin=replicated + the full label/spec/status contract.
    let dest_uid = repos
        .get(REPO_DST)
        .await
        .expect("get destination Repository")
        .uid()
        .expect("destination Repository has a uid");
    let rows = wait_until(
        "both copies materialize as replicated Snapshot CRs",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            let dest_uid = dest_uid.clone();
            async move {
                let rows = copy_rows(&client, REPL, &dest_uid).await;
                Ok((rows.len() == 2).then_some(rows))
            }
        },
    )
    .await
    .expect("exactly one copy CR per source snapshot should materialize at the destination");
    let mut copied_source_ids = BTreeSet::new();
    for row in &rows {
        let v = serde_json::to_value(row).unwrap_or_default();
        let name = row.name_any();
        // Labels at birth: the dest manifest id label matches the status id.
        let dest_id = kopia_id(row);
        assert!(
            !dest_id.is_empty(),
            "{name}: copy owns a dest kopia id: {v}"
        );
        assert_eq!(
            row.labels().get(SNAPSHOT_ID_LABEL).map(String::as_str),
            Some(dest_id.as_str()),
            "{name}: SNAPSHOT_ID_LABEL must match status.snapshot.kopiaSnapshotID: {v}"
        );
        // Spec: destination pin at create + Delete ownership, never a policy child.
        assert_eq!(
            v.pointer("/spec/repository/kind").and_then(|x| x.as_str()),
            Some("Repository"),
            "{name}: {v}"
        );
        assert_eq!(
            v.pointer("/spec/repository/name").and_then(|x| x.as_str()),
            Some(REPO_DST),
            "{name}: the spec.repository pin must name the DESTINATION: {v}"
        );
        assert_eq!(
            v.pointer("/spec/deletionPolicy").and_then(|x| x.as_str()),
            Some("Delete"),
            "{name}: a copy CR owns its migrated manifest: {v}"
        );
        assert!(
            v.pointer("/spec/policyRef").is_none(),
            "{name}: a copy CR is never a policy child: {v}"
        );
        // Status: terminal, replicated, with copiedFrom lineage.
        assert_eq!(
            v.pointer("/status/phase").and_then(|x| x.as_str()),
            Some("Succeeded"),
            "{name}: {v}"
        );
        assert_eq!(
            v.pointer("/status/origin").and_then(|x| x.as_str()),
            Some("replicated"),
            "{name}: {v}"
        );
        assert_eq!(
            v.pointer("/status/copiedFrom/repository/name")
                .and_then(|x| x.as_str()),
            Some(REPO_SRC),
            "{name}: copiedFrom names the SOURCE repository: {v}"
        );
        assert!(
            v.pointer("/status/copiedFrom/startTime")
                .and_then(|x| x.as_str())
                .is_some_and(|t| !t.is_empty()),
            "{name}: copiedFrom carries the manifest startTime: {v}"
        );
        let src_id = copied_from_source_id(row);
        assert!(
            !src_id.is_empty(),
            "{name}: copiedFrom.sourceManifestId: {v}"
        );
        copied_source_ids.insert(src_id);
        // No ownerReferences: deleting the SnapshotReplication never GCs copies.
        assert!(
            v.pointer("/metadata/ownerReferences").is_none(),
            "{name}: copy CRs must carry NO ownerReference: {v}"
        );
    }
    assert_eq!(
        copied_source_ids, src_ids,
        "copiedFrom lineage must cover EXACTLY the two source manifests"
    );

    // 6. Catalog-no-dup under a forced refresh: flip the dest catalog to a fast
    //    periodic refresh; once a scan that ran AFTER the copies landed is
    //    observable, the copies must NOT have come back as discovered rows —
    //    the origin=replicated label-arm suppression.
    let patched_at = chrono::Utc::now();
    repos
        .patch(
            REPO_DST,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "catalog": { "periodicRefresh": true, "refreshInterval": "30s" } }
            })),
        )
        .await
        .expect("patch dest catalog to a fast periodic refresh");
    wait_until(
        "a dest catalog refresh runs after the copies landed",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, REPO_DST).await;
            let refreshed = s
                .pointer("/catalog/lastRefreshAt")
                .and_then(|v| v.as_str())
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .is_some_and(|t| t.with_timezone(&chrono::Utc) > patched_at);
            // The scan seeing both manifests is an equally valid signal.
            let scanned = s
                .pointer("/storageStats/snapshotCount")
                .and_then(|v| v.as_i64())
                == Some(2);
            Ok((refreshed || scanned).then_some(()))
        },
    )
    .await
    .expect("catalog.refreshInterval=30s must re-scan the destination after replication");
    let disc = discovered_rows(&client, E2E_NAMESPACE, &dest_uid).await;
    assert!(
        disc.is_empty(),
        "a replicated copy must NEVER re-materialize as a discovered row; got {:?}",
        disc.iter().map(|d| d.name_any()).collect::<Vec<_>>()
    );

    // 7. Idempotent second run (the every-minute cron fires again naturally):
    //    lastReplicated advances and the counters flip to alreadyPresent.
    let first_stamp = s1["lastReplicated"].as_str().unwrap_or("").to_string();
    let s2 = wait_until(
        "a second replication run advances lastReplicated",
        default_timeout(),
        poll_interval(),
        || {
            let repls = repls.clone();
            let first_stamp = first_stamp.clone();
            async move {
                let s = status_json(&repls, REPL).await;
                let advanced = s
                    .get("lastReplicated")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| !t.is_empty() && t != first_stamp);
                Ok(advanced.then_some(s))
            }
        },
    )
    .await
    .expect("the cron should drive a second run");
    let run2 = &s2["lastRun"];
    assert_eq!(
        run2.get("snapshotsCopied").and_then(|v| v.as_u64()),
        Some(0),
        "an unchanged source must copy NOTHING on the second run: {s2}"
    );
    assert_eq!(
        run2.get("alreadyPresent").and_then(|v| v.as_u64()),
        Some(2),
        "the second run must recognize both copies as already present: {s2}"
    );
    assert_eq!(run2.get("failed").and_then(|v| v.as_u64()), Some(0), "{s2}");
    // Still exactly two copy CRs — the second run duplicated nothing.
    let rows_after = copy_rows(&client, REPL, &dest_uid).await;
    assert_eq!(
        rows_after.len(),
        2,
        "an idempotent re-run must not mint duplicate copy CRs"
    );

    // 8. The destination REALLY holds the data: an independent ReadOnly
    //    verifier connects with the DEST password and counts both manifests.
    let count =
        observed_snapshot_count_with_creds(&client, "e2e-srepl-verify", "srepl-dst", DST_SECRET)
            .await;
    assert_eq!(
        count, 2,
        "the destination repository must hold exactly the two migrated snapshots, got {count}"
    );

    // 9. Leak guard (#224 class): a replication slot creates NO per-run
    //    work-spec ConfigMap — the spec rides the Job env.
    for job in jobs
        .list(&ListParams::default().labels(&selector))
        .await
        .expect("list snapshot-replication Jobs")
        .items
    {
        let Some(job_name) = job.metadata.name else {
            continue;
        };
        assert!(
            cms.get_opt(&job_name)
                .await
                .expect("query ConfigMap")
                .is_none(),
            "replication slot {job_name} must not create a per-run work-spec ConfigMap"
        );
    }

    // 10. No maintenance ran for the DESTINATION as a k8s Job (its managed
    //     Maintenance CR shares the repo's name; managed maintenance is
    //     disabled above, so any Job here could only have come from the
    //     replication path). kopia-side auto-maintenance (which migrate's CLI
    //     would run) never surfaces as a Job — its suppression via
    //     `--no-auto-maintenance` is pinned by the kopia-crate integration tests.
    let maint_jobs = jobs
        .list(&ListParams::default().labels(&format!(
            "app.kubernetes.io/component=maintenance,kopiur.home-operations.com/maintenance={REPO_DST}"
        )))
        .await
        .expect("list maintenance Jobs for the destination")
        .items;
    assert!(
        maint_jobs.is_empty(),
        "no maintenance Job may run for the destination during replication; got {:?}",
        maint_jobs
            .iter()
            .filter_map(|j| j.metadata.name.clone())
            .collect::<Vec<_>>()
    );

    let _ = repls.delete(REPL, &DeleteParams::default()).await;
}
