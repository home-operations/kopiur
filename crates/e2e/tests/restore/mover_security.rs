//! The restore mover's security context: configured UID, fsGroup, inheritance from
//! the workload pod, and the privileged-mode gate.

use super::*;

const PRIVILEGED_ANNOTATION: &str = "kopiur.home-operations.com/privileged-movers";

/// The headline fix: `Restore.spec.mover.securityContext.runAsUser` reaches the
/// restore mover pod (before this, restore hardcoded UID 65532).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_mover_runs_as_configured_uid() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-uid";
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                name,
                serde_json::json!({
                    "mover": { "securityContext": {
                        "runAsUser": 2000, "runAsGroup": 2000, "runAsNonRoot": true
                    } }
                }),
            )),
        )
        .await
        .expect("create Restore with mover.securityContext");

    let job = wait_for_job(&jobs, name).await;
    assert_eq!(
        job_run_as_user(&job),
        Some(2000),
        "restore mover must run as the configured runAsUser (2000)"
    );
    cleanup_restore(&restores, name).await;
}

/// `Restore.spec.mover.podSecurityContext.fsGroup` reaches the restore mover **pod**
/// — the pod-level knob that lets an unprivileged mover populate a freshly-provisioned
/// volume (the gap container-level `securityContext` alone can't close).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_mover_pod_security_context_fsgroup_is_applied() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-fsgroup";
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                name,
                serde_json::json!({
                    "mover": {
                        "securityContext": { "runAsUser": 2000, "runAsNonRoot": true },
                        "podSecurityContext": { "fsGroup": 2000, "fsGroupChangePolicy": "OnRootMismatch" }
                    }
                }),
            )),
        )
        .await
        .expect("create Restore with mover.podSecurityContext");

    let job = wait_for_job(&jobs, name).await;
    let fs_group = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.security_context)
        .and_then(|sc| sc.fs_group);
    assert_eq!(
        fs_group,
        Some(2000),
        "restore mover pod must carry the configured fsGroup (2000)"
    );
    cleanup_restore(&restores, name).await;
}

/// `Restore.spec.mover.inheritSecurityContextFrom` copies a live workload pod's
/// securityContext onto the restore mover (UID/GID match without hard-coding).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_inherits_security_context_from_workload_pod() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;

    // A labeled workload pod running as a specific UID.
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pod = serde_json::json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": "e2e-r-inherit-pod", "namespace": E2E_NAMESPACE,
            "labels": { "app": "e2e-r-inherit" } },
        "spec": {
            "securityContext": { "fsGroup": 2500 }, // pod-level — must be inherited too
            "containers": [{
                "name": "app", "image": "registry.k8s.io/pause:3.9",
                "securityContext": { "runAsUser": 2500, "runAsGroup": 2500, "runAsNonRoot": true }
            }]
        }
    });
    let _ = pods.create(&PostParams::default(), &cr(pod)).await;
    wait_until(
        "inherit pod Running",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(pods.get_opt("e2e-r-inherit-pod").await?.filter(|p| {
                p.status
                    .as_ref()
                    .and_then(|s| s.phase.as_deref())
                    .map(|ph| ph == "Running")
                    .unwrap_or(false)
            }))
        },
    )
    .await
    .expect("workload pod Running");

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-r-inherit";
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                name,
                serde_json::json!({
                    "mover": { "inheritSecurityContextFrom": {
                        "workloadSelector": { "podSelector": { "matchLabels": { "app": "e2e-r-inherit" } } }
                    } }
                }),
            )),
        )
        .await
        .expect("create Restore with inheritSecurityContextFrom");

    let job = wait_for_job(&jobs, name).await;
    // CONTAINER-level UID inherited...
    assert_eq!(
        job_run_as_user(&job),
        Some(2500),
        "restore mover must inherit the workload pod's container runAsUser (2500)"
    );
    // ...and the POD-level fsGroup inherited too (so a fresh restore volume is writable).
    let fs_group = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.security_context)
        .and_then(|sc| sc.fs_group);
    assert_eq!(
        fs_group,
        Some(2500),
        "restore mover must inherit the workload pod's fsGroup (2500)"
    );
    cleanup_restore(&restores, name).await;
    let _ = pods
        .delete("e2e-r-inherit-pod", &DeleteParams::default())
        .await;
}

/// Create a restore (referencing the seed backup) in `E2E_NAMESPACE` with the given
/// mover spec and assert it is refused with `MoverPermitted=False`. The op-in
/// annotation is NOT set, so this asserts refusal only and leaves no namespace state.
async fn assert_restore_mover_gated(client: &Client, name: &str, mover: serde_json::Value) {
    ensure_seed_backup(client).await;
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    restores
        .create(
            &PostParams::default(),
            &cr(restore_json(name, serde_json::json!({ "mover": mover }))),
        )
        .await
        .unwrap_or_else(|e| panic!("create gated Restore {name}: {e}"));
    wait_condition(&restores, name, "MoverPermitted", "False")
        .await
        .unwrap_or_else(|_| panic!("restore {name} must be refused with MoverPermitted=False"));
    cleanup_restore(&restores, name).await;
}

/// `privilegedMode: true` alone (no securityContext) trips the restore gate.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn privileged_mode_flag_alone_gates_restore() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    assert_restore_mover_gated(
        &world.client().clone(),
        "e2e-r-privmode",
        serde_json::json!({ "privilegedMode": true }),
    )
    .await;
}

/// A POD-level `runAsUser: 0` (with a benign container) trips the restore gate — the
/// pod-level privilege check, not just the container one.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn pod_level_root_gates_restore() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    assert_restore_mover_gated(
        &world.client().clone(),
        "e2e-r-podroot",
        serde_json::json!({
            "securityContext": { "runAsUser": 1000, "runAsNonRoot": true },
            "podSecurityContext": { "runAsUser": 0 }
        }),
    )
    .await;
}

/// The privileged-mover gate guards restores too: a root restore mover is refused
/// with `MoverPermitted=False` until the restore's namespace opts in, then clears.
/// Self-contained in its own namespace (via a ClusterRepository + cross-namespace
/// snapshotRef) so the opt-in annotation doesn't leak into the other restore tests.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn privileged_restore_mover_requires_namespace_optin() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed_backup(&client).await;
    const RESTORE_NS: &str = "kopiur-e2e-privr";

    // A ClusterRepository over the same repo so a cross-namespace restore resolves it.
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    if crepos
        .get_opt("e2e-privr-crepo")
        .await
        .ok()
        .flatten()
        .is_none()
    {
        let crepo = serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "ClusterRepository",
            "metadata": { "name": "e2e-privr-crepo" },
            "spec": {
                "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
                "encryption": { "passwordSecretRef": { "name": "kopia-creds", "namespace": E2E_NAMESPACE, "key": "KOPIA_PASSWORD" } },
                "create": { "enabled": true },
                "allowedNamespaces": { "all": true }
            }
        });
        let _ = crepos.create(&PostParams::default(), &cr(crepo)).await;
    }
    wait_phase(&crepos, "e2e-privr-crepo", "Ready")
        .await
        .expect("ClusterRepository Ready");

    ensure_namespace(&client, RESTORE_NS)
        .await
        .expect("restore namespace");
    let restores: Api<Restore> = Api::namespaced(client.clone(), RESTORE_NS);
    let restore = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "e2e-privr-restore", "namespace": RESTORE_NS },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": "e2e-privr-crepo" },
            "source": { "snapshotRef": { "name": SEED_BACKUP, "namespace": E2E_NAMESPACE } },
            "target": { "pvc": { "name": "e2e-privr-dst", "capacity": "1Gi", "accessModes": ["ReadWriteOnce"] } },
            "mover": { "securityContext": { "runAsUser": 0, "runAsGroup": 0 } }
        }
    });
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create privileged Restore");

    wait_condition(&restores, "e2e-privr-restore", "MoverPermitted", "False")
        .await
        .expect("privileged restore mover refused until the namespace opts in");
    let s = status_json(&restores, "e2e-privr-restore").await;
    let msg = s
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("MoverPermitted"))
        })
        .and_then(|c| c.get("message").and_then(|m| m.as_str()))
        .unwrap_or("");
    assert!(
        msg.contains(PRIVILEGED_ANNOTATION) && msg.contains("Restore `e2e-privr-restore`"),
        "message must name the Restore and the annotation; got: {msg}"
    );

    annotate_namespace(&client, RESTORE_NS, PRIVILEGED_ANNOTATION, "true")
        .await
        .expect("annotate restore namespace");
    if let Err(e) = wait_condition(&restores, "e2e-privr-restore", "MoverPermitted", "True").await {
        // #194: leave evidence. A still-`Pending` Restore with the refusal means the
        // wake-up was lost; a `Restoring`/terminal one still carrying `False` means
        // the pre-launch clear was skipped and never revisited.
        let s = status_json(&restores, "e2e-privr-restore").await;
        panic!(
            "MoverPermitted clears once the namespace opts in: {e:#}\n\
             final status.phase={}\nfinal status.conditions={}",
            s.get("phase").unwrap_or(&serde_json::Value::Null),
            serde_json::to_string_pretty(s.get("conditions").unwrap_or(&serde_json::Value::Null))
                .unwrap_or_default(),
        );
    }

    let _ = crepos
        .delete("e2e-privr-crepo", &DeleteParams::default())
        .await;
    let nss: Api<k8s_openapi::api::core::v1::Namespace> = Api::all(client.clone());
    let _ = nss.delete(RESTORE_NS, &DeleteParams::default()).await;
}
