//! The mover's security context: inherited from the workload pod, or set explicitly.

use super::*;

/// `inheritSecurityContextFrom` (ADR §4.11): a mover with no explicit
/// `securityContext` copies one from a live workload pod, so a backup/restore runs as
/// the same UID/GID as the app it protects. This proves the resolution end-to-end —
/// the mover Job's pod template must carry the workload pod's `runAsUser`.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn mover_inherits_security_context_from_workload_pod() {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::Pod;

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();

    // A labeled workload pod running as a specific non-root UID/GID.
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let workload = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "e2e-inherit-workload",
            "namespace": E2E_NAMESPACE,
            "labels": { "app": "e2e-inherit-workload" }
        },
        "spec": {
            // Pod-level securityContext (fsGroup) AND a container-level one — the mover
            // must inherit BOTH levels, not just the container.
            "securityContext": { "fsGroup": 2000 },
            "containers": [{
                "name": "app",
                "image": "registry.k8s.io/pause:3.9",
                "securityContext": {
                    "runAsUser": 2000,
                    "runAsGroup": 2000,
                    "runAsNonRoot": true
                }
            }]
        }
    });
    pods.create(&PostParams::default(), &cr(workload))
        .await
        .expect("create labeled workload pod");
    wait_until(
        "workload pod Running",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(pods.get_opt("e2e-inherit-workload").await?.filter(|p| {
                p.status
                    .as_ref()
                    .and_then(|s| s.phase.as_deref())
                    .map(|ph| ph == "Running")
                    .unwrap_or(false)
            }))
        },
    )
    .await
    .expect("workload pod should reach Running so its securityContext can be read");

    // A Repository + a SnapshotPolicy whose mover INHERITS the pod's securityContext.
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json("e2e-inherit-repo")),
        )
        .await
        .expect("create Repository");
    wait_phase(&repos, "e2e-inherit-repo", "Ready")
        .await
        .expect("Repository should reach Ready");

    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-inherit-cfg", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-inherit-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "mover": {
                "inheritSecurityContextFrom": {
                    "workloadSelector": { "podSelector": { "matchLabels": { "app": "e2e-inherit-workload" } } }
                }
            }
        }
    });
    configs
        .create(&PostParams::default(), &cr(cfg))
        .await
        .expect("create SnapshotPolicy with inheritSecurityContextFrom");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-inherit-backup",
                "e2e-inherit-cfg",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    // The mover Job's pod template must carry the inherited UID (2000), proving the
    // controller resolved the workload pod's securityContext into the run.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let job = wait_until(
        "mover Job created with inherited securityContext",
        default_timeout(),
        poll_interval(),
        || async {
            let Some(job) = jobs.get_opt("e2e-inherit-backup").await? else {
                return Ok(None);
            };
            let uid = job
                .spec
                .as_ref()
                .and_then(|s| s.template.spec.as_ref())
                .and_then(|p| p.containers.first())
                .and_then(|c| c.security_context.as_ref())
                .and_then(|sc| sc.run_as_user);
            Ok(uid.map(|_| job))
        },
    )
    .await
    .expect("mover Job should be created carrying an inherited securityContext");
    let pod_spec = job.spec.and_then(|s| s.template.spec).expect("pod spec");
    // CONTAINER-level: inherited runAsUser.
    let uid = pod_spec
        .containers
        .first()
        .and_then(|c| c.security_context.as_ref())
        .and_then(|sc| sc.run_as_user);
    assert_eq!(
        uid,
        Some(2000),
        "mover must inherit the workload's container runAsUser (2000), got {uid:?}"
    );
    // POD-level: inherited fsGroup (the part container-level inheritance can't carry).
    let fs_group = pod_spec
        .security_context
        .as_ref()
        .and_then(|sc| sc.fs_group);
    assert_eq!(
        fs_group,
        Some(2000),
        "mover must inherit the workload's pod-level fsGroup (2000), got {fs_group:?}"
    );

    // Cleanup (E2E_NAMESPACE persists across tests).
    let _ = repos
        .delete("e2e-inherit-repo", &DeleteParams::default())
        .await;
    let _ = configs
        .delete("e2e-inherit-cfg", &DeleteParams::default())
        .await;
    let _ = backups
        .delete("e2e-inherit-backup", &DeleteParams::default())
        .await;
    let _ = pods
        .delete("e2e-inherit-workload", &DeleteParams::default())
        .await;
}

/// Explicit `SnapshotPolicy.spec.mover.securityContext` (container) AND
/// `podSecurityContext` (pod, e.g. fsGroup) both reach the backup mover pod — the
/// non-inherit counterpart of the test above, proving the explicit knobs thread through.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn backup_mover_applies_explicit_security_and_pod_context() {
    use k8s_openapi::api::batch::v1::Job;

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
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json("e2e-scctx-repo")),
        )
        .await
        .expect("create Repository");
    wait_phase(&repos, "e2e-scctx-repo", "Ready")
        .await
        .expect("Repository Ready");

    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-scctx-cfg", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-scctx-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "mover": {
                "securityContext": { "runAsUser": 3000, "runAsGroup": 3000, "runAsNonRoot": true },
                "podSecurityContext": { "fsGroup": 3000 }
            }
        }
    });
    configs
        .create(&PostParams::default(), &cr(cfg))
        .await
        .expect("create SnapshotPolicy with explicit mover security contexts");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-scctx-backup",
                "e2e-scctx-cfg",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let job = wait_until(
        "backup mover Job created",
        default_timeout(),
        poll_interval(),
        || async { jobs.get_opt("e2e-scctx-backup").await },
    )
    .await
    .expect("backup mover Job should be created");
    let pod = job.spec.and_then(|s| s.template.spec).expect("pod spec");
    assert_eq!(
        pod.containers
            .first()
            .and_then(|c| c.security_context.as_ref())
            .and_then(|sc| sc.run_as_user),
        Some(3000),
        "container securityContext.runAsUser must reach the backup mover"
    );
    assert_eq!(
        pod.security_context.as_ref().and_then(|sc| sc.fs_group),
        Some(3000),
        "podSecurityContext.fsGroup must reach the backup mover pod"
    );

    let _ = repos
        .delete("e2e-scctx-repo", &DeleteParams::default())
        .await;
    let _ = configs
        .delete("e2e-scctx-cfg", &DeleteParams::default())
        .await;
    let _ = backups
        .delete("e2e-scctx-backup", &DeleteParams::default())
        .await;
}
