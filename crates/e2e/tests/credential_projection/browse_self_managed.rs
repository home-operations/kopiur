//! #893: with projection off, a browse session loads the Secret the user placed
//! in the namespace, exactly as that namespace's backups do.

use super::*;

/// **Browse a self-managed Secret.** The `ClusterRepository` keeps its Secret in
/// the operator namespace and does NOT allow projection; the policy does not opt
/// in; the workload namespace holds a same-named Secret the user copied in by hand
/// (the `kopiur-e2e-xns` fixture's own `kopia-s3-creds`). The backup there runs on
/// that Secret, and so must a browse session: the listing succeeds, the session
/// Job loads the Secret by its own name, carries no projection label, and no
/// operator copy is written. Before #893 the session was refused, telling the user
/// to set `credentialProjection.allowed`, while the backup beside it succeeded.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn a_browse_session_uses_the_users_own_secret_when_projection_is_off() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::WorkloadNs])
        .await
        .expect("provision MinIO + workload namespace (source PVC + its own creds Secret)");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), WORKLOAD_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), WORKLOAD_NS);
    let secrets: Api<Secret> = Api::namespaced(client.clone(), WORKLOAD_NS);
    let jobs: Api<Job> = Api::namespaced(client.clone(), WORKLOAD_NS);

    let crepo = "e2e-proj-selfmgd-crepo";
    let cfg = "e2e-proj-selfmgd-cfg";
    let backup = "e2e-proj-selfmgd";
    let sessions =
        kube::api::ListParams::default().labels("kopiur.home-operations.com/session=browse");

    // The user's hand-placed copy: the precondition the issue describes.
    assert!(
        secrets.get_opt(SECRET_S3_CREDS).await.unwrap().is_some(),
        "the workload namespace must hold its own {SECRET_S3_CREDS} Secret"
    );

    // Rerun hygiene: a killed run leaves a warm session, a policy and a snapshot
    // behind. The repository (projection NOT allowed) is created once and kept.
    let _ = run_cli(&["-n", WORKLOAD_NS, "session", "end", backup]);
    if crepos.get_opt(crepo).await.unwrap().is_none() {
        let mut repo = s3_cluster_repository_json(crepo, "kopiur-proj-selfmgd");
        repo["spec"]["credentialProjection"] = serde_json::json!({ "allowed": false });
        crepos
            .create(&PostParams::default(), &cr(repo))
            .await
            .expect("create S3 ClusterRepository without projection");
    }
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = configs.delete(cfg, &DeleteParams::default()).await;
    wait_until(
        "a previous attempt's policy and snapshot to be gone",
        default_timeout(),
        poll_interval(),
        || async {
            let gone =
                backups.get_opt(backup).await?.is_none() && configs.get_opt(cfg).await?.is_none();
            Ok::<_, kube::Error>(gone.then_some(()))
        },
    )
    .await
    .expect("a previous attempt's objects should be deletable");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    // 1. The backup runs on the self-managed Secret (this already worked).
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(WORKLOAD_NS, cfg, crepo, false)),
        )
        .await
        .expect("create SnapshotPolicy without projection");
    wait_until(
        &format!("Snapshot {WORKLOAD_NS}/{backup} created"),
        default_timeout(),
        poll_interval(),
        || async {
            backups
                .create(
                    &PostParams::default(),
                    &cr(snapshot_json_unlabelled(WORKLOAD_NS, backup, cfg, retain())),
                )
                .await
                .map(Some)
                .or_else(|e| match e {
                    kube::Error::Api(ae) if ae.code == 409 => Ok(None),
                    other => Err(other),
                })
        },
    )
    .await
    .expect("create Snapshot");
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("the self-managed backup should succeed, so there is something to browse");

    // 2. Browsing it succeeds too: the #893 regression.
    let out = run_cli(&["-n", WORKLOAD_NS, "ls", backup]);
    assert!(
        out.success,
        "ls of a self-managed snapshot failed.\nstdout: {}\nstderr: {}",
        out.stdout, out.stderr
    );

    // 3. The session loads the user's Secret by its own name; nothing is copied.
    let session = jobs
        .list(&sessions)
        .await
        .expect("list session Jobs")
        .items
        .into_iter()
        .find(|j| {
            j.owner_references()
                .iter()
                .any(|o| o.kind == "ClusterRepository" && o.name == crepo)
        })
        .expect("ls must have started a session Job for the repository");
    let job_name = session.name_any();
    assert!(
        !session
            .labels()
            .contains_key("kopiur.home-operations.com/session-creds"),
        "a self-managed session must not ask the operator for a copy"
    );
    let env_from: Vec<String> = session
        .spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .into_iter()
        .flat_map(|p| p.containers.iter())
        .flat_map(|c| c.env_from.iter().flatten())
        .filter_map(|e| e.secret_ref.as_ref().map(|r| r.name.clone()))
        .collect();
    assert!(
        env_from.iter().any(|n| n == SECRET_S3_CREDS),
        "the session must load the user's own {SECRET_S3_CREDS}, got {env_from:?}"
    );
    let copy_name = format!("{job_name}-creds-0");
    assert!(
        secrets.get_opt(&copy_name).await.unwrap().is_none(),
        "no operator copy {copy_name} may be written for a self-managed session"
    );

    let out = run_cli(&["-n", WORKLOAD_NS, "session", "end", backup]);
    assert!(out.success, "session end failed: {}", out.stderr);

    // The repository last, once nothing that needs it to finish deleting is left.
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = configs.delete(cfg, &DeleteParams::default()).await;
    let _ = wait_until(
        "the policy and snapshot to be gone before their repository",
        default_timeout(),
        poll_interval(),
        || async {
            let gone =
                backups.get_opt(backup).await?.is_none() && configs.get_opt(cfg).await?.is_none();
            Ok::<_, kube::Error>(gone.then_some(()))
        },
    )
    .await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}
