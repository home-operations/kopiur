//! Inheriting the security context: merging with explicit, root shadowing and the fallback.

use super::*;

/// Block until no non-kopiur pod mounts the shared `e2e-src` claim, then assert it.
///
/// Scenarios in this file share one namespace and one source claim; a leftover consumer
/// silently changes what `pvcConsumer` resolves. Any test whose meaning depends on the
/// absence of a consumer must establish that, not assume it.
async fn wait_no_consumer_of_source(client: &Client) {
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let squatters = wait_until(
        "no workload pod mounts e2e-src",
        default_timeout(),
        poll_interval(),
        || async {
            let all = pods.list(&Default::default()).await?.items;
            let names: Vec<String> = all
                .iter()
                .filter(|p| kopiur_api::secctx_compat::pod_mounts_claim(p, "e2e-src"))
                .filter(|p| !kopiur_api::secctx_compat::is_managed_by_kopiur(p))
                .filter_map(|p| p.metadata.name.clone())
                .collect();
            // `Some(..)` ends the wait; keep polling while any consumer lingers.
            Ok(names.is_empty().then_some(names))
        },
    )
    .await;
    assert!(
        squatters.is_ok(),
        "precondition failed: a pod still mounts `e2e-src`, so pvcConsumer would RESOLVE and \
         this scenario cannot test the no-pod fallback. A sibling test in this file most \
         likely panicked before its cleanup ran — fix that failure first; this one is \
         collateral."
    );
}

/// Scenario (d) — **§1 merge + §6 discovery.** `inheritSecurityContextFrom` alongside an
/// explicit `securityContext` was webhook-rejected before; it must now be accepted, the
/// explicit UID must WIN on the mover Job (explicit is the higher merge layer), and the run
/// must report `InheritOverridden` so that win is never silent.
///
/// The last part is what makes the merge safe to ship: explicit-wins means a `runAsUser`
/// written as a "fallback" pins the mover forever and stops tracking the workload, and the
/// compat condition is positive-only so it stays silent on exactly this shape.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn inherit_plus_explicit_merges_with_explicit_winning_and_says_so() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // The workload runs as 2500; the recipe insists on 1000.
    pods.create(
        &PostParams::default(),
        &cr(workload_pod_json("e2e-scc-ovr-consumer", 2500, 2500)),
    )
    .await
    .expect("create workload pod");
    wait_pod_running(&pods, "e2e-scc-ovr-consumer").await;

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json("e2e-scc-ovr-repo")),
        )
        .await
        .expect("create Repository");

    let policy = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-scc-ovr-policy", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-scc-ovr-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "mover": {
                // Previously webhook-rejected as mutually exclusive.
                "inheritSecurityContextFrom": { "pvcConsumer": {} },
                "securityContext": { "runAsUser": 1000 }
            }
        }
    });
    policies
        .create(&PostParams::default(), &cr(policy))
        .await
        .expect("inherit + explicit securityContext must be accepted");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-scc-ovr-backup",
                "e2e-scc-ovr-policy",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    let job = wait_until(
        "mover Job created",
        default_timeout(),
        poll_interval(),
        || async { jobs.get_opt("e2e-scc-ovr-backup").await },
    )
    .await
    .expect("mover Job should be created");

    let uid = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.containers.first().cloned())
        .and_then(|c| c.security_context)
        .and_then(|sc| sc.run_as_user);
    assert_eq!(
        uid,
        Some(1000),
        "the explicit runAsUser must win over the inherited 2500 — explicit is the higher \
         merge layer; got {uid:?}"
    );

    let (status, reason) = wait_inherited_condition(&backups, "e2e-scc-ovr-backup").await;
    assert_eq!(status, "False");
    assert_eq!(
        reason, "InheritOverridden",
        "overriding an inherited UID must be reported — otherwise inherit is a silent no-op \
         that stops following the workload"
    );

    cleanup(
        &client,
        "e2e-scc-ovr-repo",
        "e2e-scc-ovr-policy",
        "e2e-scc-ovr-backup",
        "e2e-scc-ovr-consumer",
    )
    .await;
}

/// Scenario (g) — **the moverDefaults-shadowing regression (the matter-server report).**
/// The workload pins root ONLY at the pod level (`spec.securityContext.runAsUser: 0`, no
/// container-level context); the Repository's `moverDefaults.securityContext` pins uid 1000
/// at the container level. The inherited identity is the higher merge layer and must win:
/// the mover Job runs as uid 0 (with `runAsNonRoot` cleared by INV-1, since
/// `runAsNonRoot: true` + uid 0 is a kubelet-rejected contradiction) and inheritance reports
/// the healthy `InheritApplied`. Pre-fix, the moverDefaults container value shadowed the
/// inherited pod-level uid across dimensions (the kubelet's `container ?? pod` rule), the
/// mover silently ran as 1000, and the condition blamed moverDefaults "by design".
///
/// A root mover needs the privileged-movers namespace opt-in, so this scenario annotates the
/// e2e namespace up front and removes the annotation in cleanup. No sibling in this file
/// asserts gate-refusal behavior, so the temporary opt-in cannot change their outcomes.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn moverdefaults_uid_cannot_shadow_an_inherited_pod_level_root() {
    use kube::api::{Patch, PatchParams};

    const PRIVILEGED_ANNOTATION: &str = "kopiur.home-operations.com/privileged-movers";

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    kopiur_e2e::annotate_namespace(&client, E2E_NAMESPACE, PRIVILEGED_ANNOTATION, "true")
        .await
        .expect("annotate namespace for privileged movers");

    // PRECONDITION: no leftover consumer on `e2e-src`. pvcConsumer picks Running-first
    // then by name, and a lingering sibling pod (they all sort before
    // `e2e-scc-shadow-consumer`) would displace this scenario's pod as the inherit
    // source, turning the assertions below into noise about the wrong workload.
    wait_no_consumer_of_source(&client).await;

    // The matter-server shape: identity pinned ONLY at the pod level, container context absent.
    let workload = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "e2e-scc-shadow-consumer",
            "namespace": E2E_NAMESPACE,
            "labels": { "app": "e2e-scc-shadow-consumer" }
        },
        "spec": {
            "securityContext": { "runAsUser": 0, "runAsGroup": 0 },
            "containers": [{
                "name": "app",
                "image": "registry.k8s.io/pause:3.9",
                "volumeMounts": [{ "name": "src", "mountPath": "/data" }]
            }],
            "volumes": [{ "name": "src", "persistentVolumeClaim": { "claimName": "e2e-src" } }]
        }
    });
    pods.create(&PostParams::default(), &cr(workload))
        .await
        .expect("create pod-level-root workload pod");
    wait_pod_running(&pods, "e2e-scc-shadow-consumer").await;

    // The reported repository shape: moverDefaults pins uid/gid 1000 at the container
    // level. Over an ISOLATED repo dir (`scc-shadow`) — not this file's shared `/repo`
    // PVC — because every mover of THIS repository (bootstrap included) runs as 1000,
    // and a kopia repo's 0600 control files are only readable by the uid that wrote
    // them: pointing this at the shared repo would poison it for the 65532 siblings
    // (and their 65532-owned files would fail this repo's bootstrap right back).
    common::ensure_repo(&client, "scc-shadow").await;
    repos
        .create(
            &PostParams::default(),
            &cr(common::repository_json(
                "e2e-scc-shadow-repo",
                "scc-shadow",
                serde_json::json!({
                    "moverDefaults": {
                        "securityContext": { "runAsUser": 1000, "runAsGroup": 1000 }
                    }
                }),
            )),
        )
        .await
        .expect("create Repository with moverDefaults uid");

    let policy = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-scc-shadow-policy", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-scc-shadow-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            // Inherit only — no explicit securityContext anywhere in the recipe.
            "mover": { "inheritSecurityContextFrom": { "pvcConsumer": {} } }
        }
    });
    policies
        .create(&PostParams::default(), &cr(policy))
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-scc-shadow-backup",
                "e2e-scc-shadow-policy",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    let job = wait_until(
        "mover Job created",
        default_timeout(),
        poll_interval(),
        || async { jobs.get_opt("e2e-scc-shadow-backup").await },
    )
    .await
    .expect("mover Job should be created — a root inherit with the namespace opt-in must run");

    let sc = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.containers.first().cloned())
        .and_then(|c| c.security_context);
    let uid = sc.as_ref().and_then(|s| s.run_as_user);
    assert_eq!(
        uid,
        Some(0),
        "the workload's pod-level uid 0 is the higher merge layer and must win over \
         moverDefaults' container-level 1000; got {uid:?}"
    );
    assert_eq!(
        sc.as_ref().and_then(|s| s.run_as_non_root),
        Some(false),
        "INV-1 must clear the hardened runAsNonRoot:true for a root mover, or the kubelet \
         wedges the pod in CreateContainerConfigError"
    );

    let (status, reason) = wait_inherited_condition(&backups, "e2e-scc-shadow-backup").await;
    assert_eq!(
        (status.as_str(), reason.as_str()),
        ("True", "InheritApplied"),
        "the inherited identity survived every layer, so inheritance must report the \
         healthy verdict — not InheritOverridden blaming moverDefaults"
    );

    cleanup(
        &client,
        "e2e-scc-shadow-repo",
        "e2e-scc-shadow-policy",
        "e2e-scc-shadow-backup",
        "e2e-scc-shadow-consumer",
    )
    .await;
    // Remove the privileged-movers opt-in so the namespace returns to its default posture.
    let nss: Api<k8s_openapi::api::core::v1::Namespace> = Api::all(client.clone());
    let _ = nss
        .patch(
            E2E_NAMESPACE,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({
                "metadata": { "annotations": { PRIVILEGED_ANNOTATION: serde_json::Value::Null } }
            })),
        )
        .await;
}

/// Scenario (e) — **§3 fallback.** With NO workload pod mounting the source, inheritance
/// cannot resolve. Previously the Backup was always held. If the recipe's explicit context
/// pins a real identity, that context is the deliberate fallback: the run proceeds on it and
/// reports `InheritFallback`.
///
/// Note there is deliberately no workload pod created here at all — that is the scenario.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn inherit_falls_back_to_the_explicit_context_when_no_pod_resolves() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // PRECONDITION, asserted rather than assumed: this scenario's whole point is that NO pod
    // mounts the source, but every sibling scenario parks one on the same `e2e-src` claim in
    // this namespace. A sibling that panics before its cleanup leaves its pod behind, inherit
    // then RESOLVES, no fallback happens, and this test fails with a confusing
    // condition-timeout that points here instead of at the real culprit. Wait (siblings clean
    // up with grace_period=0, but the API is eventually-consistent) and fail loudly naming the
    // squatter.
    wait_no_consumer_of_source(&client).await;

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json("e2e-scc-fb-repo")),
        )
        .await
        .expect("create Repository");

    let policy = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-scc-fb-policy", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-scc-fb-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "mover": {
                "inheritSecurityContextFrom": { "pvcConsumer": {} },
                // The fallback: pins a real identity, so it can stand in for a workload's.
                "securityContext": { "runAsUser": 1000 }
            }
        }
    });
    policies
        .create(&PostParams::default(), &cr(policy))
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-scc-fb-backup",
                "e2e-scc-fb-policy",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");

    // A Job at all is the point: with no fallback this run would be held indefinitely.
    let job = wait_until(
        "mover Job created despite no resolvable workload pod",
        default_timeout(),
        poll_interval(),
        || async { jobs.get_opt("e2e-scc-fb-backup").await },
    )
    .await
    .expect(
        "the run must PROCEED on the explicit fallback context, not be held — that is the \
         whole point of §3",
    );

    let uid = job
        .spec
        .and_then(|s| s.template.spec)
        .and_then(|p| p.containers.first().cloned())
        .and_then(|c| c.security_context)
        .and_then(|sc| sc.run_as_user);
    assert_eq!(uid, Some(1000), "the mover must run as the fallback UID");

    let (status, reason) = wait_inherited_condition(&backups, "e2e-scc-fb-backup").await;
    assert_eq!(status, "False");
    assert_eq!(
        reason, "InheritFallback",
        "falling back must be reported — the run is NOT tracking the workload"
    );

    cleanup(
        &client,
        "e2e-scc-fb-repo",
        "e2e-scc-fb-policy",
        "e2e-scc-fb-backup",
        // No workload pod in this scenario; cleanup tolerates the 404.
        "e2e-scc-fb-absent",
    )
    .await;
}
