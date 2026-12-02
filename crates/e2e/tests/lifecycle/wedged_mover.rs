//! A mover pod that cannot start: a root inherit is valid, a wedge fails fast.

use super::*;

/// Regression for the production wedge (`invariants` INV-1): inheriting a **root**
/// workload's `runAsUser: 0` must yield a *valid* root mover — `runAsNonRoot: false` +
/// `runAsUser: 0` — NOT the contradictory `runAsNonRoot: true` + `runAsUser: 0` that the
/// kubelet rejects with "container's runAsUser breaks non-root policy", parking the pod in
/// `CreateContainerConfigError` forever. Proves the fix end-to-end: the Job spec carries the
/// normalized context AND the kubelet starts the mover (the Snapshot reaches a terminal phase
/// without wedging) — instead of parking it in `CreateContainerConfigError`.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn root_workload_inherit_yields_valid_root_mover_not_a_wedge() {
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

    // Reading root-owned data requires a root mover, which is gated on the namespace
    // opt-in. Opt in for the duration of the test; reset to "false" in cleanup so the
    // shared E2E namespace doesn't stay privileged for later tests.
    annotate_namespace(
        &client,
        E2E_NAMESPACE,
        "kopiur.home-operations.com/privileged-movers",
        "true",
    )
    .await
    .expect("opt the namespace into privileged movers");

    // A labeled workload pod that runs as ROOT (uid 0, no runAsNonRoot) — the matrix /
    // mssql shape that produced the wedge.
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let workload = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "e2e-root-workload",
            "namespace": E2E_NAMESPACE,
            "labels": { "app": "e2e-root-workload" }
        },
        "spec": {
            "containers": [{
                "name": "app",
                "image": "registry.k8s.io/pause:3.9",
                "securityContext": { "runAsUser": 0, "runAsGroup": 0 }
            }]
        }
    });
    pods.create(&PostParams::default(), &cr(workload))
        .await
        .expect("create root workload pod");
    wait_until(
        "root workload pod Running",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(pods.get_opt("e2e-root-workload").await?.filter(|p| {
                p.status
                    .as_ref()
                    .and_then(|s| s.phase.as_deref())
                    .map(|ph| ph == "Running")
                    .unwrap_or(false)
            }))
        },
    )
    .await
    .expect("root workload pod should reach Running so its securityContext can be read");

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json("e2e-root-repo")),
        )
        .await
        .expect("create Repository");
    wait_phase(&repos, "e2e-root-repo", "Ready")
        .await
        .expect("Repository should reach Ready");

    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-root-cfg", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-root-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "mover": {
                "inheritSecurityContextFrom": {
                    "workloadSelector": { "podSelector": { "matchLabels": { "app": "e2e-root-workload" } } }
                }
            }
        }
    });
    configs
        .create(&PostParams::default(), &cr(cfg))
        .await
        .expect("create SnapshotPolicy inheriting the root workload's context");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-root-backup",
                "e2e-root-cfg",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    // The mover Job's container must carry the NORMALIZED root context: runAsUser:0 AND
    // runAsNonRoot:false — never the contradictory runAsNonRoot:true that wedges.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let job = wait_until(
        "root mover Job created",
        default_timeout(),
        poll_interval(),
        || async { jobs.get_opt("e2e-root-backup").await },
    )
    .await
    .expect("mover Job should be created");
    let sc = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.containers.into_iter().next())
        .and_then(|c| c.security_context)
        .expect("mover container securityContext");
    assert_eq!(
        sc.run_as_user,
        Some(0),
        "mover must inherit the root workload's runAsUser:0"
    );
    assert_eq!(
        sc.run_as_non_root,
        Some(false),
        "runAsNonRoot MUST be normalized to false for a root UID (else CreateContainerConfigError wedge), got {:?}",
        sc.run_as_non_root
    );

    // The regression this guards: the inherited-root context is ACCEPTED by the kubelet and
    // the mover container STARTS, rather than being parked in `CreateContainerConfigError`
    // (the `{runAsNonRoot:true, runAsUser:0}` wedge). Whether the backup then *succeeds*
    // depends on repo/source file permissions — a uid-0 mover keeps the hardened
    // `drop:[ALL]` (no `DAC_OVERRIDE`) and `fsGroup` is a no-op on the hostPath repo, so a
    // root mover reading a 65532-owned filesystem repo is a separate concern other tests
    // cover. So: the Snapshot must reach a TERMINAL phase and must NOT have wedged.
    wait_until(
        "root-inherit Snapshot reaches a terminal phase (started, not wedged)",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&backups, "e2e-root-backup").await;
            let phase = s.get("phase").and_then(|p| p.as_str()).unwrap_or_default();
            Ok(matches!(phase, "Succeeded" | "Failed").then_some(()))
        },
    )
    .await
    .expect("the inherited-root mover must run to a terminal phase, not hang");
    let reason = status_json(&backups, "e2e-root-backup")
        .await
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|conds| {
            conds
                .iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("Ready"))
        })
        .and_then(|c| c.get("reason").and_then(|r| r.as_str()))
        .unwrap_or_default()
        .to_string();
    assert_ne!(
        reason, "MoverPodWedged",
        "the inherited-root mover must START (valid root context: runAsUser:0 + \
         runAsNonRoot:false), never wedge in CreateContainerConfigError"
    );

    // Cleanup; reset the namespace opt-in so it doesn't leak to other tests.
    let _ = repos
        .delete("e2e-root-repo", &DeleteParams::default())
        .await;
    let _ = configs
        .delete("e2e-root-cfg", &DeleteParams::default())
        .await;
    let _ = backups
        .delete("e2e-root-backup", &DeleteParams::default())
        .await;
    let _ = pods
        .delete("e2e-root-workload", &DeleteParams::default())
        .await;
    let _ = annotate_namespace(
        &client,
        E2E_NAMESPACE,
        "kopiur.home-operations.com/privileged-movers",
        "false",
    )
    .await;
}

/// Regression for Fix B: a mover pod stuck in a non-starting state (here `Unschedulable`
/// via an impossible CPU request on the recipe's mover) must fail the Snapshot FAST — within
/// `failurePolicy.podStartupDeadlineSeconds` — with the `MoverPodWedged` reason, instead of
/// hanging until the 48h `activeDeadlineSeconds` backstop while the kubelet hammers the API.
/// Also asserts the wedged Job is reaped (no orphaned pod left behind).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn wedged_mover_pod_fails_fast_instead_of_hanging() {
    use k8s_openapi::api::batch::v1::Job;

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();

    // A normal Repository — its bootstrap mover MUST be able to schedule, so the wedge
    // goes on the *recipe* (below), not moverDefaults (which would also poison bootstrap
    // and the repo would never reach Ready).
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json("e2e-wedge-repo")),
        )
        .await
        .expect("create Repository");
    wait_phase(&repos, "e2e-wedge-repo", "Ready")
        .await
        .expect("Repository should reach Ready");

    // The SnapshotPolicy's mover requests an impossible amount of CPU (10000 cores) → its
    // pod is `Unschedulable` on every node. Requests-only (no matching limit) so it passes
    // the requests<=limits validator; recipe-scoped so ONLY the snapshot mover wedges, not
    // the repo bootstrap. A deterministic wedge the securityContext normalizer can't resolve.
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-wedge-cfg", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-wedge-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight (before the mover
            // Job is even created) rather than exercising the Unschedulable wedge.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "mover": { "resources": { "requests": { "cpu": "10000" } } }
        }
    });
    configs
        .create(&PostParams::default(), &cr(cfg))
        .await
        .expect("create SnapshotPolicy whose mover can never be scheduled");

    // A short grace so the test fails fast deterministically.
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backup = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "e2e-wedge-backup", "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": "e2e-wedge-cfg" },
            "deletionPolicy": "Retain",
            "failurePolicy": { "podStartupDeadlineSeconds": 15 }
        }
    });
    backups
        .create(&PostParams::default(), &cr(backup))
        .await
        .expect("create Snapshot with a short wedged-pod grace");

    // It must reach Failed (not hang in Running/Pending) with the wedged-pod reason.
    wait_phase(&backups, "e2e-wedge-backup", "Failed")
        .await
        .expect("a wedged (Unschedulable) mover must fail fast, not hang for ~48h");
    let status = status_json(&backups, "e2e-wedge-backup").await;
    let reason = status
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|conds| {
            conds
                .iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("Ready"))
        })
        .and_then(|c| c.get("reason").and_then(|r| r.as_str()))
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        reason, "MoverPodWedged",
        "the failure reason must identify the wedged pod, got {reason:?}"
    );

    // The wedged Job (and its pod) must be reaped — not left orphaned to hammer the API.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "wedged mover Job reaped",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(jobs
                .get_opt("e2e-wedge-backup")
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the wedged Job must be deleted (cascade) so no orphaned pod survives");

    // Leak guard (the "605 ConfigMaps" fix): the wedged teardown deletes the
    // work-spec ConfigMap along with the Job — a bare Job delete used to
    // orphan it until the Snapshot CR was deleted.
    let cms: Api<k8s_openapi::api::core::v1::ConfigMap> =
        Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "wedged mover's work-spec ConfigMap reaped",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(cms
                .get_opt("e2e-wedge-backup")
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the wedged run's work-spec ConfigMap must be deleted with its Job");

    // Cleanup.
    let _ = repos
        .delete("e2e-wedge-repo", &DeleteParams::default())
        .await;
    let _ = configs
        .delete("e2e-wedge-cfg", &DeleteParams::default())
        .await;
    let _ = backups
        .delete("e2e-wedge-backup", &DeleteParams::default())
        .await;
}
