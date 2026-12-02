//! A browse session reads through a projected copy that goes away with it.

use super::*;

/// **Browse through a projected copy.** A snapshot taken with projection into the
/// creds-less namespace is browsed there: the session Job names a copy of the
/// ClusterRepository's Secret, the operator writes it owned by the Job, the read
/// succeeds, and ending the session removes the copy. Driven through the CLI, whose
/// in-cluster session is the same `kopiur_ops` path the console uses.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn a_browse_session_reads_through_a_copy_that_goes_with_it() {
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
    let jobs: Api<Job> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-browse-crepo";
    let cfg = "e2e-proj-browse-cfg";
    let backup = "e2e-proj-browse";
    let sessions =
        kube::api::ListParams::default().labels("kopiur.home-operations.com/session=browse");

    // Rerun hygiene. A killed run leaves a warm session, a policy and a snapshot
    // behind, and maybe the repository with a gate closed. The repository goes
    // first and open, since a policy cannot finish deleting without it; then the
    // leftovers are deleted and waited out.
    let _ = run_cli(&["-n", PROJECTION_NS, "session", "end", backup]);
    match crepos.get_opt(crepo).await.unwrap() {
        Some(_) => {
            crepos
                .patch(
                    crepo,
                    &PatchParams::default(),
                    &Patch::Merge(serde_json::json!({ "spec": {
                        "credentialProjection": { "allowed": true },
                        "allowedNamespaces": { "list": null, "all": true }
                    }})),
                )
                .await
                .expect("reopen the ClusterRepository's gates");
        }
        None => {
            crepos
                .create(
                    &PostParams::default(),
                    &cr(s3_cluster_repository_json(crepo, "kopiur-proj-browse")),
                )
                .await
                .expect("create S3 ClusterRepository");
        }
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
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(PROJECTION_NS, cfg, crepo, true)),
        )
        .await
        .expect("create SnapshotPolicy with projection");
    wait_until(
        &format!("Snapshot {PROJECTION_NS}/{backup} created"),
        default_timeout(),
        poll_interval(),
        || async {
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
        .expect("the projected backup should succeed, so there is something to browse");

    // 1. The listing succeeds where the namespace holds no credential Secret.
    let out = run_cli(&["-n", PROJECTION_NS, "ls", backup]);
    assert!(
        out.success,
        "ls through a projected session failed.\nstdout: {}\nstderr: {}",
        out.stdout, out.stderr
    );

    // 2. The copy is the one the Job asks for, owned by that Job.
    let session = jobs
        .list(&sessions)
        .await
        .expect("list session Jobs")
        .items
        .into_iter()
        .find(|j| {
            j.labels()
                .get("kopiur.home-operations.com/session-creds")
                .is_some_and(|v| v == "projected")
        })
        .expect("ls must have started a projected session Job");
    let job_name = session.name_any();
    let copy_name = format!("{job_name}-creds-0");
    let copy = secrets
        .get_opt(&copy_name)
        .await
        .expect("read the session's copy")
        .unwrap_or_else(|| panic!("the operator must have written {copy_name}"));
    assert!(
        copy.owner_references()
            .iter()
            .any(|o| o.kind == "Job" && o.name == job_name && o.controller == Some(true)),
        "the copy must be owned by the session Job, so it goes with the session"
    );

    // 3. Ending the session takes the copy with it.
    let out = run_cli(&["-n", PROJECTION_NS, "session", "end", backup]);
    assert!(out.success, "session end failed: {}", out.stderr);
    wait_until(
        &format!("{PROJECTION_NS}/{copy_name} to go with its session"),
        default_timeout(),
        poll_interval(),
        || async {
            secrets
                .get_opt(&copy_name)
                .await
                .map(|s| if s.is_none() { Some(()) } else { None })
        },
    )
    .await
    .expect("the copy must be garbage-collected with the session Job");

    // 4. A gate only the operator can check (allowedNamespaces) is refused with
    //    its reason, read off the session Job at once, and once fixed the
    //    operator's re-check lets a retry through the same session.
    let set_namespaces = |namespaces: serde_json::Value| {
        let crepos = crepos.clone();
        async move {
            crepos
                .patch(
                    crepo,
                    &PatchParams::default(),
                    &Patch::Merge(serde_json::json!({
                        "spec": { "allowedNamespaces": namespaces }
                    })),
                )
                .await
                .expect("change allowedNamespaces")
        }
    };
    // A merge patch: null the other arm, or the union holds two keys.
    set_namespaces(serde_json::json!({ "all": null, "list": [E2E_NAMESPACE] })).await;
    let refused_at = std::time::Instant::now();
    let out = run_cli(&["-n", PROJECTION_NS, "ls", backup]);
    assert!(
        !out.success,
        "ls must be refused while the namespace is outside allowedNamespaces.\nstdout: {}\nstderr: {}",
        out.stdout, out.stderr
    );
    assert!(
        out.stderr.contains("allowedNamespaces"),
        "the operator's refusal must reach the person browsing: {}",
        out.stderr
    );
    assert!(
        refused_at.elapsed() < std::time::Duration::from_secs(120),
        "a refusal ends the wait, not the readiness deadline"
    );
    set_namespaces(serde_json::json!({ "list": null, "all": true })).await;
    let out = run_cli(&["-n", PROJECTION_NS, "ls", backup]);
    assert!(
        out.success,
        "once allowed, the operator's re-check must let the session start.\nstderr: {}",
        out.stderr
    );
    let out = run_cli(&["-n", PROJECTION_NS, "session", "end", backup]);
    assert!(out.success, "session end failed: {}", out.stderr);

    // 5. With the owner's allow withdrawn, a new session is refused, naming it.
    crepos
        .patch(
            crepo,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "credentialProjection": { "allowed": false } }
            })),
        )
        .await
        .expect("withdraw the owner's allow");
    let out = run_cli(&["-n", PROJECTION_NS, "ls", backup]);
    assert!(!out.success, "ls must be refused once allowed is false");
    assert!(
        out.stderr.contains("spec.credentialProjection.allowed"),
        "the refusal must name the setting to change: {}",
        out.stderr
    );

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
