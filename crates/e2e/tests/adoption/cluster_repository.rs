//! Scenario 3: adoption through a ClusterRepository across namespaces.

use super::*;

// --- Scenario 3: cross-namespace ClusterRepository adoption -----------------------

const S3_BUCKET: &str = "kopiur-adopt-crepo";

/// CROSS-NAMESPACE adoption for a `ClusterRepository` — the cluster-wide-LIST guard.
/// A foreign snapshot's identity hostname places its `discovered` row in the WORKLOAD
/// namespace, while the adopting `SnapshotPolicy` lives in the OPERATOR namespace (a
/// hostname override matches the foreign identity). Adoption must find the discovered
/// row cluster-wide and create the adopted row in the POLICY's namespace — a
/// policy-namespaced LIST would miss it. After a delete→recreate the adoption
/// re-converges cross-namespace.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cluster_repository_adoption_cross_namespace() {
    let Some(world) = World::connect().await else {
        return;
    };
    // WorkloadNs implies Minio; Filesystem gives the operator-namespace source PVC the
    // policy references (its sourcePath is overridden, so only the name is needed).
    world
        .ensure(&[Need::WorkloadNs, Need::Filesystem])
        .await
        .expect("provision MinIO + workload namespace + operator source PVC");
    let client: Client = world.client().clone();

    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const CREPO: &str = "e2e-adopt-crepo";
    const POLICY: &str = "app"; // username default = policy name = "app"

    // Foreign writer: one snapshot under identity `app@<workload-ns>:/data/app`. The
    // hostname is the workload namespace, so the ClusterRepository places its
    // discovered row THERE.
    run_seeder(
        &client,
        "e2e-adopt-crepo-seed",
        &[
            SeedStep::WipeBucket { bucket: S3_BUCKET },
            SeedStep::WriteFile {
                dir: "app",
                file: "f.txt",
                content: "cross-ns-adopt",
            },
            SeedStep::CreateRepo {
                bucket: S3_BUCKET,
                username: "app",
                hostname: consts::WORKLOAD_NS,
            },
            SeedStep::Snapshot { dir: "app" },
        ],
    )
    .await;

    // Adopt-only ClusterRepository, open to all namespaces (so the OPERATOR-namespace
    // policy is tenancy-allowed AND the WORKLOAD-namespace placement is allowed), fast
    // refresh, maintenance off.
    crepos
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "ClusterRepository",
                "metadata": { "name": CREPO },
                "spec": {
                    "backend": { "s3": {
                        "bucket": S3_BUCKET,
                        "endpoint": consts::MINIO_ENDPOINT,
                        "region": "us-east-1",
                        "tls": { "disableTls": true },
                        "auth": { "secretRef": {
                            "name": consts::SECRET_S3_CREDS, "namespace": E2E_NAMESPACE
                        } }
                    }},
                    "encryption": { "passwordSecretRef": {
                        "name": consts::SECRET_S3_CREDS,
                        "namespace": E2E_NAMESPACE,
                        "key": "KOPIA_PASSWORD"
                    }},
                    "create": { "enabled": false },
                    "maintenance": { "enabled": false },
                    "allowedNamespaces": { "all": true },
                    "catalog": { "periodicRefresh": true, "refreshInterval": "30s" }
                }
            })),
        )
        .await
        .expect("create adopting ClusterRepository");
    wait_phase(&crepos, CREPO, "Ready")
        .await
        .expect("adopting ClusterRepository should reach Ready");

    let crepo_uid = crepos
        .get(CREPO)
        .await
        .expect("get ClusterRepository")
        .uid()
        .expect("ClusterRepository uid");
    let want_identity = format!("app@{}:/data/app", consts::WORKLOAD_NS);

    // The discovered row lands in the WORKLOAD namespace (identity hostname).
    wait_until(
        "the foreign snapshot is discovered in the WORKLOAD namespace",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            let crepo_uid = crepo_uid.clone();
            let want = want_identity.clone();
            async move {
                let rows = discovered_rows(&client, consts::WORKLOAD_NS, &crepo_uid)
                    .await
                    .unwrap_or_default();
                Ok(rows.iter().any(|r| row_identity(r) == want).then_some(()))
            }
        },
    )
    .await
    .expect("the discovered row must be placed in the workload namespace by identity hostname");

    // The adopting policy lives in the OPERATOR namespace, but a hostname override +
    // sourcePathOverride make its resolved identity EXACTLY the foreign one — so it
    // adopts the WORKLOAD-namespace row cross-namespace (the cluster-wide-LIST fix).
    let policy_json = |name: &str| -> serde_json::Value {
        snapshot_policy_json(
            E2E_NAMESPACE,
            name,
            "ClusterRepository",
            CREPO,
            serde_json::json!({
                "identity": { "hostname": consts::WORKLOAD_NS },
                "sources": [ { "pvc": { "name": consts::PVC_SRC }, "sourcePathOverride": "/data/app" } ],
                "retention": { "keepLatest": 20 }
            }),
        )
    };

    // Assert cross-namespace adoption converges: an `origin=adopted` row appears in the
    // POLICY's (operator) namespace with the foreign identity, twice (create, then
    // delete→recreate).
    let assert_adopts = |round: &'static str| {
        let client = client.clone();
        let want = want_identity.clone();
        async move {
            wait_until(
                &format!("[{round}] adopted row appears in the POLICY (operator) namespace"),
                Duration::from_secs(420),
                poll_interval(),
                || {
                    let client = client.clone();
                    let want = want.clone();
                    async move {
                        let rows = config_labeled(&client, E2E_NAMESPACE, POLICY).await;
                        let adopted = rows.iter().find(|r| {
                            r.labels().get(ORIGIN_LABEL).map(String::as_str) == Some("adopted")
                                && status_origin(r) == "adopted"
                                && row_identity(r) == want
                        });
                        Ok(adopted.cloned())
                    }
                },
            )
            .await
            .unwrap_or_else(|e| panic!("[{round}] cross-namespace adoption must converge: {e}"))
        }
    };

    policies
        .create(&PostParams::default(), &cr(policy_json(POLICY)))
        .await
        .expect("create the adopting SnapshotPolicy in the operator namespace");
    let first = assert_adopts("create").await;
    assert_eq!(
        first.namespace().as_deref(),
        Some(E2E_NAMESPACE),
        "the adopted row must live in the POLICY's namespace ({E2E_NAMESPACE}), not the discovered row's"
    );

    // Delete the policy (Retain cascade) → the adopted row is released, kopia retained,
    // rediscovered (back in the workload namespace). Recreate → adoption re-converges.
    policies
        .delete(POLICY, &DeleteParams::default())
        .await
        .expect("delete the adopting SnapshotPolicy");
    wait_until(
        "the policy + its adopted child drain",
        Duration::from_secs(240),
        poll_interval(),
        || async {
            let children = config_labeled(&client, E2E_NAMESPACE, POLICY).await;
            let gone = policies.get_opt(POLICY).await?.is_none();
            Ok((children.is_empty() && gone).then_some(()))
        },
    )
    .await
    .expect("the policy and its adopted child must drain");

    policies
        .create(&PostParams::default(), &cr(policy_json(POLICY)))
        .await
        .expect("recreate the adopting SnapshotPolicy");
    let second = assert_adopts("recreate").await;
    assert_eq!(
        second.namespace().as_deref(),
        Some(E2E_NAMESPACE),
        "after delete→recreate, cross-namespace adoption must again land the adopted row in the policy namespace"
    );

    // Cleanup (best-effort; cluster-scoped objects persist across reused clusters).
    for r in config_labeled(&client, E2E_NAMESPACE, POLICY).await {
        let _ = Api::<Snapshot>::namespaced(client.clone(), E2E_NAMESPACE)
            .delete(&r.name_any(), &DeleteParams::default())
            .await;
    }
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = crepos.delete(CREPO, &DeleteParams::default()).await;
}
