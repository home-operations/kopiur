//! A ClusterRepository places discovered snapshots by identity hostname.

use super::*;

/// `ClusterRepository` import: discovered snapshots are placed in the namespace
/// their identity hostname names (when it exists and passes `allowedNamespaces`),
/// else in `catalog.fallbackNamespace` (ADR §2.3):
/// - identity `app@<workload-ns>:/data/app` → the row lands IN the workload ns;
/// - identity `app@no-such-ns:/data/stray` → the row lands in the fallback ns.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cluster_repository_places_discovered_snapshots_by_identity_hostname() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::WorkloadNs])
        .await
        .expect("provision MinIO + workload namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());

    run_seeder(
        &client,
        "e2e-import-crepo-seed",
        &[
            SeedStep::WipeBucket {
                bucket: "kopiur-import-crepo",
            },
            SeedStep::WriteFile {
                dir: "app",
                file: "f.txt",
                content: "in-workload-ns",
            },
            SeedStep::CreateRepo {
                bucket: "kopiur-import-crepo",
                username: "app",
                hostname: consts::WORKLOAD_NS,
            },
            SeedStep::Snapshot { dir: "app" },
            SeedStep::ConnectRepo {
                bucket: "kopiur-import-crepo",
                username: "app",
                hostname: "no-such-ns",
            },
            SeedStep::WriteFile {
                dir: "stray",
                file: "g.txt",
                content: "fallback-bound",
            },
            SeedStep::Snapshot { dir: "stray" },
        ],
    )
    .await;

    let name = "e2e-import-crepo";
    crepos
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "ClusterRepository",
                "metadata": { "name": name },
                "spec": {
                    "backend": { "s3": {
                        "bucket": "kopiur-import-crepo",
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
                    "allowedNamespaces": { "list": [consts::WORKLOAD_NS] },
                    "catalog": { "fallbackNamespace": E2E_NAMESPACE }
                }
            })),
        )
        .await
        .expect("create adopting ClusterRepository");
    wait_phase(&crepos, name, "Ready")
        .await
        .expect("adopting ClusterRepository should reach Ready");
    wait_until(
        "both discovered rows are placed",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&crepos, name).await;
            let n = s
                .pointer("/catalog/discoveredBackupCount")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            Ok((n == 2).then_some(()))
        },
    )
    .await
    .expect("both foreign snapshots should be placed (identity ns + fallback)");

    let crepo_uid = crepos
        .get(name)
        .await
        .expect("get ClusterRepository")
        .uid()
        .expect("uid");
    // The allowed-namespace identity landed IN that namespace…
    let in_workload = discovered_rows(&client, consts::WORKLOAD_NS, &crepo_uid)
        .await
        .expect("list discovered Snapshots");
    assert_eq!(
        in_workload.len(),
        1,
        "the row for identity hostname={} lands in that namespace",
        consts::WORKLOAD_NS
    );
    assert_eq!(
        row_identity(&in_workload[0]),
        format!("app@{}:/data/app", consts::WORKLOAD_NS)
    );
    // …with the cluster-scoped owner (legal: namespaced dependent, cluster owner).
    let v = serde_json::to_value(&in_workload[0]).unwrap();
    assert_eq!(
        v.pointer("/metadata/ownerReferences/0/kind")
            .and_then(|x| x.as_str()),
        Some("ClusterRepository"),
        "{v}"
    );
    // The unknown-hostname identity fell back to catalog.fallbackNamespace.
    let in_fallback = discovered_rows(&client, E2E_NAMESPACE, &crepo_uid)
        .await
        .expect("list discovered Snapshots");
    assert_eq!(
        in_fallback.len(),
        1,
        "the row for an unknown identity hostname lands in catalog.fallbackNamespace"
    );
    assert_eq!(row_identity(&in_fallback[0]), "app@no-such-ns:/data/stray");

    // Best-effort cleanup (cluster-scoped objects persist across reused clusters).
    let _ = crepos.delete(name, &DeleteParams::default()).await;
}
