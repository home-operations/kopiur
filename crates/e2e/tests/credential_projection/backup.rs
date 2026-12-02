//! Projection for backups: it enables a backup without local creds, copies do not
//! accumulate, and without projection the backup blocks.

use super::*;

/// **Projection ON.** A `ClusterRepository` with `credentialProjection.enabled`
/// backs a Snapshot in a namespace that has NO creds Secret. The operator projects a
/// kopiur-managed copy there (owned by the Snapshot), the mover runs to `Succeeded`,
/// and deleting the Snapshot garbage-collects the projected Secret.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn projection_enables_backup_in_a_namespace_without_creds() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace (source PVC, no creds Secret)");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), PROJECTION_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), PROJECTION_NS);
    let secrets: Api<Secret> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-crepo";
    let cfg = "e2e-proj-cfg";
    let backup = "e2e-proj-backup";
    let projected = format!("{backup}-creds-0");

    // Sanity: the projection namespace really has no source creds Secret.
    assert!(
        secrets.get_opt(SECRET_S3_CREDS).await.unwrap().is_none(),
        "projection namespace must start without the creds Secret"
    );

    // 1. ClusterRepository bootstraps against S3 → Ready.
    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-proj-crepo")),
        )
        .await
        .expect("create S3 ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    // 2. SnapshotPolicy (projection ON) + Snapshot in the creds-less projection namespace.
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(PROJECTION_NS, cfg, crepo, true)),
        )
        .await
        .expect("create SnapshotPolicy with projection");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                PROJECTION_NS,
                backup,
                cfg,
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    assert_mover_rbac_minted(&client, PROJECTION_NS).await;

    // 3. The operator projected the credential Secret into the namespace, owned by
    //    the Snapshot and labeled kopiur-managed, with the password key copied. The
    //    copy is transient — it exists only while the mover Job can still load it, and
    //    step 5 asserts it is gone once the run ends — so this reads it while the run
    //    is live (projection precedes Job creation; the Job then runs for seconds).
    let proj = wait_until(
        &format!("projected Secret {PROJECTION_NS}/{projected}"),
        default_timeout(),
        poll_interval(),
        || async { secrets.get_opt(&projected).await },
    )
    .await
    .expect("the operator must project the credential Secret into the mover namespace");
    let owners = proj.metadata.owner_references.unwrap_or_default();
    assert!(
        owners
            .iter()
            .any(|o| o.kind == "Snapshot" && o.name == backup),
        "projected Secret must be owned by its Snapshot (valid same-namespace ownerRef for GC)"
    );
    let labels = proj.metadata.labels.unwrap_or_default();
    assert_eq!(
        labels
            .get("app.kubernetes.io/managed-by")
            .map(String::as_str),
        Some("kopiur"),
        "projected Secret must be labeled kopiur-managed"
    );
    assert!(
        proj.data
            .as_ref()
            .is_some_and(|d| d.contains_key("KOPIA_PASSWORD")),
        "projected Secret must carry the repository password key"
    );

    // 4. The Snapshot completes — proving the projected creds actually worked.
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("Snapshot using projected credentials should reach Succeeded");

    // 5. The copy is RECLAIMED now the run is over (#240). This is the assertion the
    //    ownerRef check in step 3 cannot make, and its absence is exactly how the leak
    //    shipped green: the ownerRef was always valid, and the copy was always owned —
    //    by a Snapshot that is retained for the whole GFS window, so GC would not have
    //    come for it for months. A projected copy holds live repository credentials;
    //    its life is the mover Job's, not the CR's.
    wait_until(
        &format!("projected Secret {PROJECTION_NS}/{projected} to be reclaimed"),
        default_timeout(),
        poll_interval(),
        || async {
            secrets
                .get_opt(&projected)
                .await
                .map(|s| if s.is_none() { Some(()) } else { None })
        },
    )
    .await
    .expect("the projected credential copy must be reclaimed once the run is terminal");

    let done = backups.get(backup).await.expect("re-read Snapshot");
    let reaped = done
        .status
        .as_ref()
        .and_then(|s| s.cleanup.as_ref())
        .and_then(|c| c.creds_reaped_at.as_ref());
    assert!(
        reaped.is_some(),
        "the reap must be stamped on status.cleanup.credsReapedAt — the stamp is what \
         makes every later steady-state reconcile of this terminal Snapshot free"
    );

    backups
        .delete(backup, &DeleteParams::default())
        .await
        .expect("delete Snapshot");
    let _ = configs.delete(cfg, &DeleteParams::default()).await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}

/// **The leak guard (#240).** Two backups from one policy, each into a creds-less
/// namespace via projection. Afterwards the namespace must hold **zero** projected
/// copies — the count is flat across runs, not one more per run.
///
/// This asserts the property that actually failed. The pre-existing projection test
/// asserts that the copy exists and is correctly owned, and both were true for every
/// one of the hundreds of copies a leaking cluster accumulated: the copy's NAME was
/// stable per CR, but a `Snapshot` IS the per-run object, so one stable copy per CR
/// was still one live credential copy per backup. Assert the population, not the name.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn projected_copies_do_not_accumulate_across_runs() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), PROJECTION_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), PROJECTION_NS);
    let secrets: Api<Secret> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-leak-crepo";
    let cfg = "e2e-leak-cfg";

    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-leak-crepo")),
        )
        .await
        .expect("create S3 ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(PROJECTION_NS, cfg, crepo, true)),
        )
        .await
        .expect("create SnapshotPolicy with projection");

    // Two runs, exactly as a SnapshotSchedule would mint them: a fresh per-run CR each
    // time. Under the bug this leaves two live credential copies behind, and a third
    // run would leave three.
    for run in ["e2e-leak-run-1", "e2e-leak-run-2"] {
        backups
            .create(
                &PostParams::default(),
                &cr(snapshot_json_unlabelled(PROJECTION_NS, run, cfg, retain())),
            )
            .await
            .unwrap_or_else(|e| panic!("create Snapshot {run}: {e}"));
        wait_phase(&backups, run, "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("Snapshot {run} should reach Succeeded: {e}"));
    }

    // Both runs are terminal, so every copy they projected is dead weight.
    //
    // Counted over THIS test's runs rather than every projected copy in the namespace:
    // a `Maintenance`/verification copy is one-per-CR and is deliberately kept between
    // its cron slots, so a namespace-wide "zero copies" assertion would silently depend
    // on which other scenarios in this file ran first. The property that must hold is
    // the per-RUN one — N backups leave zero copies behind, for any N.
    let survivors = wait_until(
        "the runs' projected credential copies to be reclaimed",
        default_timeout(),
        poll_interval(),
        || async {
            let lp = kube::api::ListParams::default().labels(
                "app.kubernetes.io/managed-by=kopiur,app.kubernetes.io/component=credentials",
            );
            secrets.list(&lp).await.map(|list| {
                let names: Vec<String> = list
                    .items
                    .iter()
                    .map(|s| s.name_any())
                    .filter(|n| n.starts_with("e2e-leak-run-"))
                    .collect();
                names.is_empty().then_some(names)
            })
        },
    )
    .await;

    assert!(
        survivors.is_ok(),
        "a backup's projected credential copy must not survive its run — after both \
         Snapshots reached Succeeded the namespace still holds their copies. That is the \
         leak: one live copy of the repository password per backup, per namespace, kept \
         for the whole GFS retention window because the copy is owned by a per-run CR."
    );

    let _ = backups
        .delete("e2e-leak-run-1", &DeleteParams::default())
        .await;
    let _ = backups
        .delete("e2e-leak-run-2", &DeleteParams::default())
        .await;
    let _ = configs.delete(cfg, &DeleteParams::default()).await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}

/// **Projection OFF (default).** Without `credentialProjection`, a Snapshot in a
/// namespace lacking the creds Secret blocks on `CredentialsAvailable=False` and
/// never launches a mover — the self-managed default is unchanged.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn without_projection_a_backup_blocks_on_missing_credentials() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), PROJECTION_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-off-crepo";
    let cfg = "e2e-proj-off-cfg";
    let backup = "e2e-proj-off-backup";

    // ClusterRepository → Ready (bootstrap runs in the operator namespace where its
    // Secret lives).
    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-proj-off")),
        )
        .await
        .expect("create S3 ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    // SnapshotPolicy with projection OFF (the default), in the creds-less namespace.
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(PROJECTION_NS, cfg, crepo, false)),
        )
        .await
        .expect("create SnapshotPolicy without projection");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                PROJECTION_NS,
                backup,
                cfg,
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    // The Snapshot blocks Pending with an actionable CredentialsAvailable=False — it
    // must NOT progress to Running/Succeeded without the Secret.
    wait_until(
        &format!("{backup} reports CredentialsAvailable=False"),
        default_timeout(),
        poll_interval(),
        || async {
            let status = status_json(&backups, backup).await;
            let blocked = status
                .get("conditions")
                .and_then(|c| c.as_array())
                .map(|conds| {
                    conds.iter().any(|c| {
                        c.get("type").and_then(|t| t.as_str()) == Some("CredentialsAvailable")
                            && c.get("status").and_then(|s| s.as_str()) == Some("False")
                    })
                })
                .unwrap_or(false);
            Ok(blocked.then_some(()))
        },
    )
    .await
    .expect(
        "a non-projecting Snapshot must surface CredentialsAvailable=False when the Secret is absent",
    );
    let phase = status_json(&backups, backup)
        .await
        .get("phase")
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    assert_ne!(
        phase, "Succeeded",
        "the blocked Snapshot must not have succeeded"
    );
    assert_ne!(
        phase, "Running",
        "the blocked Snapshot must not have launched a mover"
    );

    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = configs.delete(cfg, &DeleteParams::default()).await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}
