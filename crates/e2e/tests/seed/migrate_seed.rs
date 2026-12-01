//! Seeding a repository by migrating history from another repository.

use super::*;

/// Scenario 2 — the migrate-mode drill: `seed.from.repository`.
///
/// Where blob mode copies storage, migrate mode copies SNAPSHOTS between two
/// independently-encrypted repositories with `kopia snapshot migrate`. Three
/// things only a live run can prove, and all three are asserted:
///
/// * the source repository's OWN kopia password reached the mover (the seeded
///   repository has a different one, so a source connect that fell back to the
///   local password could not have opened it);
/// * migrate mode creates the local repository ITSELF — `create.enabled` is
///   `false` here, and a seed-armed bootstrap never takes the create fallback;
/// * `kopia snapshot migrate` preserves identity, so a restore BY IDENTITY off
///   the seeded copy resolves the source's history.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn migrate_seed_copies_history_from_another_repository_and_keeps_its_identity() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const SOURCE: &str = "e2e-seed-mig-src";
    const POLICY: &str = "e2e-seed-mig-pol";
    const BACKUP: &str = "e2e-seed-mig-b1";
    const SEEDED: &str = "e2e-seed-mig-dst";
    const SEEDED_SECRET: &str = "kopia-seed-mig-creds";
    // DIFFERENT from the shared `kopia-creds` password — the whole point.
    const SEEDED_PASSWORD: &str = "e2e-seed-migrate-password-789";

    // The source repository, with real history under a real identity. Created
    // HERE rather than by `ensure_seed` (which is idempotent and will find it
    // present) so the REPLICA can carry its own `moverDefaults.throttle` — the
    // base layer the per-CR `seed.migrate.throttle.source` override below has to
    // merge over. Caps are deliberately GENEROUS: the point is to prove the
    // limits reach kopia on the replica's connection, and a low byte cap is far
    // more punitive than nominal on a small-object cold-cache migrate, which
    // would only make this scenario slow and flaky.
    ensure_repo(&client, "seed-mig-src").await;
    {
        let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        create_idempotent(
            &repos,
            &cr(repository_json(
                SOURCE,
                "seed-mig-src",
                serde_json::json!({
                    "moverDefaults": { "throttle": {
                        "downloadBytesPerSecond": consts::THROTTLE_BYTES_PER_SECOND,
                        "readOpsPerSecond": 10000
                    } }
                }),
            )),
            "create the seed SOURCE Repository with moverDefaults.throttle",
        )
        .await;
    }
    ensure_seed(&client, SOURCE, POLICY, BACKUP, "seed-mig-src").await;
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let source_identity = snapshot_identity(&backups, BACKUP).await;

    // The seeded repository's own password.
    {
        use kopiur_e2e::apply::{Fixture, apply_all};
        use kopiur_e2e::builders;
        let fixtures: Vec<Fixture> = vec![
            builders::opaque_secret(
                E2E_NAMESPACE,
                SEEDED_SECRET,
                &[(consts::KEY_KOPIA_PASSWORD, SEEDED_PASSWORD)],
            )
            .into(),
        ];
        apply_all(&client, &fixtures)
            .await
            .expect("provision the seeded repository's password Secret");
    }

    ensure_repo(&client, "seed-mig-dst").await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repos,
        &cr(repository_json_with(
            SEEDED,
            "seed-mig-dst",
            // Beside the source's `/repo` in the same pod — see the module docs.
            SECOND_REPO_PATH,
            SEEDED_SECRET,
            serde_json::json!({
                // Deliberately OFF: migrate mode runs `repository create`
                // itself, and a seed-armed bootstrap never takes the create
                // fallback — so reaching Ready here proves both at once.
                "create": { "enabled": false },
                // #374: a migrate seed opens THREE kopia connections in one pod
                // — the replica (read-only), this repository's own seed-local
                // client (which `snapshot migrate` reopens, and which has no
                // speed flags of its own, making it the ONLY cap on the heaviest
                // transfer kopiur performs) and the post-seed bootstrap
                // reconnect. All must be capped; the assertion below counts the
                // mover's log line per pod. Non-binding at 100 MiB/s over a
                // local hostPath.
                "moverDefaults": {
                    "throttle": {
                        "uploadBytesPerSecond": consts::THROTTLE_BYTES_PER_SECOND,
                        "writeOpsPerSecond": 10000
                    }
                },
                "seed": {
                    "from": { "repository": { "kind": "Repository", "name": SOURCE } },
                    // Per-CR, per-side overrides (#374). Each side sets ONE knob,
                    // so the merged block must also carry the knob that side's
                    // repository defaulted — the field-wise merge, end to end.
                    // `source` is the REPLICA, `destination` this repository.
                    "migrate": {
                        "parallel": 2,
                        "throttle": {
                            "source": { "downloadBytesPerSecond": 209715200 },
                            "destination": { "uploadBytesPerSecond": 209715200 }
                        }
                    }
                }
            }),
        )),
        "create the migrate-seeded Repository",
    )
    .await;
    let live = repos.get(SEEDED).await.expect("get the seeded Repository");
    assert_eq!(
        serde_json::to_value(&live.spec)
            .unwrap_or_default()
            .pointer("/seed/from/repository/name")
            .and_then(|v| v.as_str()),
        Some(SOURCE),
        "spec.seed.from.repository must have survived admission"
    );
    // Bare spec fields, not a `{"spec": ...}` wrapper — read the throttle back
    // too, or the log-count assertion below would pass vacuously against a repo
    // that never carried a cap.
    assert_eq!(
        live.spec
            .mover_defaults
            .as_ref()
            .and_then(|m| m.throttle.as_ref())
            .and_then(|t| t.upload_bytes_per_second),
        Some(consts::THROTTLE_BYTES_PER_SECOND),
        "moverDefaults.throttle must survive onto the seeded Repository"
    );
    // The per-side seed overrides too — an apiserver whose CRD schema predates
    // them PRUNES them silently, which is the exact #374 symptom this change is
    // about, and the log-count assertion below would then pass for the wrong
    // reason (the repositories' own defaults alone).
    {
        let seed = live
            .spec
            .seed
            .as_ref()
            .and_then(|s| s.migrate.as_ref())
            .and_then(|m| m.throttle.as_ref())
            .unwrap_or_else(|| {
                panic!(
                    "spec.seed.migrate.throttle survived admission (a pruned field means a stale \
                     CRD): {:?}",
                    live.spec.seed
                )
            });
        assert_eq!(
            seed.source
                .as_ref()
                .and_then(|t| t.download_bytes_per_second),
            Some(209_715_200),
            "the REPLICA-side override must survive: {seed:?}"
        );
        assert_eq!(
            seed.destination
                .as_ref()
                .and_then(|t| t.upload_bytes_per_second),
            Some(209_715_200),
            "the DESTINATION-side override must survive: {seed:?}"
        );
    }

    wait_seeded(&repos, SEEDED, "True", "Seeded").await;
    wait_phase(&repos, SEEDED, "Ready")
        .await
        .expect("a migrate-seeded repository must reach Ready");
    let status = status_json(&repos, SEEDED).await;
    let seed_status = status
        .get("seed")
        .unwrap_or_else(|| panic!("a seeded repository must record status.seed; got {status}"));
    assert_eq!(
        seed_status.get("mode").and_then(|v| v.as_str()),
        Some("migrate"),
        "status.seed: {seed_status}"
    );
    assert!(
        seed_status
            .get("snapshotsCopied")
            .and_then(|v| v.as_i64())
            .is_some_and(|n| n >= 1),
        "a migrate seed must report the manifests it copied; status.seed: {seed_status}"
    );

    // #374 regression guard for the highest-value call sites of the fix: every
    // connection a migrate seed opens. The arithmetic for THIS pod, which is why
    // the number is 3:
    //
    //   probe connect     0 — the backend is uninitialized, so the connect FAILS
    //                         (that failure is what arms the seed) and never
    //                         reaches its throttle;
    //   replica connect  +1 — the read-only source open, capped from
    //                         `replicaThrottle` (source repo defaults ⊕
    //                         seed.migrate.throttle.source);
    //   seed-local       +1 — this repository under its own kopia config, the
    //                         only cap `snapshot migrate` can honor;
    //   post-seed        +1 — the bootstrap reconnect after the copy.
    //
    // Counting per pod is load-bearing: the same selector also matches later
    // catalog-rescan/probe pods that log it once each, and a bare `contains` (or
    // a count across pods) would stay green with any one application deleted.
    kopiur_e2e::wait::wait_for_pod_log_times(
        &client,
        E2E_NAMESPACE,
        &format!("kopiur.home-operations.com/repository={SEEDED}"),
        consts::THROTTLE_APPLIED_LOG,
        3,
    )
    .await
    .expect(
        "the seeding mover must cap ALL THREE of its connections — the replica read, the \
         seed's local connect and the post-seed reconnect (#374); two occurrences means one \
         of them is uncapped",
    );

    // Identity survives the migrate, so a restore keyed on the SOURCE's
    // identity finds the history in the SEEDED repository.
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restore = "e2e-seed-mig-restore";
    let _ = restores.delete(restore, &DeleteParams::default()).await;
    create_idempotent(
        &restores,
        &cr(restore_json(
            restore,
            SEEDED,
            serde_json::json!({ "identity": source_identity }),
        )),
        "create the identity Restore against the migrate-seeded repository",
    )
    .await;
    wait_phase(&restores, restore, "Completed")
        .await
        .expect("an identity restore off a migrate-seeded repository must Complete");
    let rs = status_json(&restores, restore).await;
    assert_eq!(
        rs.get("sourceKind").and_then(|v| v.as_str()),
        Some("Identity"),
        "status: {rs}"
    );
    assert!(
        rs.pointer("/resolved/kopiaSnapshotID")
            .and_then(|v| v.as_str())
            .is_some_and(|id| !id.is_empty()),
        "the restore must resolve a real migrated snapshot (migrate mints NEW manifest ids in \
         the destination repository, so the id differs from the source's — what must survive \
         is the identity it was recorded under). status: {rs}"
    );

    let _ = restores.delete(restore, &DeleteParams::default()).await;
}
