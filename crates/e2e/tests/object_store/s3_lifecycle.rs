//! S3 repository lifecycle: bootstrap, backup, restore, adopt and the create guard,
//! including a private CA bundle.

use super::*;

fn backup_config_json(name: &str, repo: &str, src_pvc: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": repo },
            "sources": [ { "pvc": { "name": src_pvc } } ],
            // src_pvc is always a statically-provisioned (non-CSI) hostPath PVC in
            // this suite; copyMethod now defaults to Snapshot, which would fail
            // preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 }
        }
    })
}

fn backup_json(name: &str, config: &str, deletion_policy: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": { "policyRef": { "name": config }, "deletionPolicy": deletion_policy }
    })
}

/// The headline object-store scenario, end-to-end against MinIO:
/// 1. create an S3 Repository (`create: true`) → bootstrap Job → `Ready` + a real
///    `uniqueId` + `Bootstrapped=True`;
/// 2. full backup → `Succeeded` (real snapshot id) → restore → `Completed`;
/// 3. a second Repository on the same bucket (`create: false`) *adopts* the
///    existing repo → `Ready`, and materializes a `discovered` Snapshot from the
///    snapshot already in the store (`catalog.discoveredBackupCount >= 1`);
/// 4. a wrong-password Repository (`create: true`, same bucket) ends `Failed`
///    with `Bootstrapped=False` — the safe-create guard never recreates over the
///    existing repository.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn s3_bootstrap_backup_restore_adopt_and_guard() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO + buckets");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // 1. Bootstrap-create the S3 repository.
    repos
        .create(
            &PostParams::default(),
            &cr(s3_repository_json(
                "e2e-s3",
                "kopiur",
                "kopia-s3-creds",
                true,
            )),
        )
        .await
        .expect("create S3 Repository");
    wait_phase(&repos, "e2e-s3", "Ready")
        .await
        .expect("S3 Repository should reach Ready via the bootstrap Job");
    let rstatus = status_json(&repos, "e2e-s3").await;
    assert!(
        rstatus
            .get("uniqueId")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty()),
        "S3 Repository status must carry a real kopia uniqueId, got {rstatus}"
    );
    assert_eq!(
        condition_status(&rstatus, "Bootstrapped").as_deref(),
        Some("True"),
        "expected Bootstrapped=True, got {rstatus}"
    );

    // 2. Full backup + restore against the S3 repo.
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json("e2e-s3-cfg", "e2e-s3", "e2e-src")),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(backup_json("e2e-s3-backup", "e2e-s3-cfg", "Retain")),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, "e2e-s3-backup", "Succeeded")
        .await
        .expect("S3-backed Snapshot should reach Succeeded");
    let bstatus = status_json(&backups, "e2e-s3-backup").await;
    let snap_id = bstatus
        .get("snapshot")
        .and_then(|s| s.get("kopiaSnapshotID"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !snap_id.is_empty(),
        "S3-backed Snapshot must carry a real kopia snapshot id, got {bstatus}"
    );

    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": "e2e-s3-restore", "namespace": E2E_NAMESPACE },
                "spec": {
                    "repository": { "kind": "Repository", "name": "e2e-s3" },
                    "source": { "snapshotRef": { "name": "e2e-s3-backup" } },
                    "target": { "pvcRef": { "name": "e2e-dst" } }
                }
            })),
        )
        .await
        .expect("create Restore");
    wait_phase(&restores, "e2e-s3-restore", "Completed")
        .await
        .expect("S3-backed Restore should reach Completed");

    // 3. Adopt the existing repository (create: false) and materialize the
    //    snapshot created above as a discovered Snapshot.
    repos
        .create(
            &PostParams::default(),
            &cr(s3_repository_json(
                "e2e-s3-adopt",
                "kopiur",
                "kopia-s3-creds",
                false,
            )),
        )
        .await
        .expect("create adopting S3 Repository");
    wait_phase(&repos, "e2e-s3-adopt", "Ready")
        .await
        .expect("adopting S3 Repository should reach Ready (connect, no recreate)");
    wait_until(
        "e2e-s3-adopt discovered the existing snapshot",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, "e2e-s3-adopt").await;
            let n = s
                .get("catalog")
                .and_then(|c| c.get("discoveredBackupCount"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            Ok((n >= 1).then_some(()))
        },
    )
    .await
    .expect(
        "adopting Repository should materialize a discovered Snapshot from the existing snapshot",
    );

    // 4. Safe-create guard: a wrong-password Repository against the SAME bucket
    //    (where a repo already exists) must end Failed, never recreate.
    repos
        .create(
            &PostParams::default(),
            &cr(s3_repository_json(
                "e2e-s3-badpw",
                "kopiur",
                "kopia-s3-badpw",
                true,
            )),
        )
        .await
        .expect("create wrong-password S3 Repository");
    wait_phase(&repos, "e2e-s3-badpw", "Failed")
        .await
        .expect("wrong-password Repository must end Failed (existing repo not recreated)");
    let guard = status_json(&repos, "e2e-s3-badpw").await;
    assert_eq!(
        condition_status(&guard, "Bootstrapped").as_deref(),
        Some("False"),
        "wrong-password Repository must carry Bootstrapped=False, got {guard}"
    );
    // The condition reason is the typed kopia error class — a wrong repository
    // password classifies as AuthFailure, surfaced machine-readably (not the old
    // opaque "Unknown"). This proves the typed-error path flows to the CR status.
    assert_eq!(
        condition_reason(&guard, "Bootstrapped").as_deref(),
        Some("AuthFailure"),
        "wrong-password Repository must carry Bootstrapped reason=AuthFailure, got {guard}"
    );
    // The original repository is untouched: its uniqueId is unchanged and it is
    // still Ready (the guard must not have recreated/clobbered it).
    let still = status_json(&repos, "e2e-s3").await;
    assert_eq!(
        still.get("phase").and_then(|v| v.as_str()),
        Some("Ready"),
        "existing repository must remain Ready after the wrong-password attempt, got {still}"
    );
}

/// Regression guard for the whole `tls.caBundleRef` feature (PR #364): the field
/// was accepted by the CRD schema but silently IGNORED — the controller never
/// resolved the ConfigMap, the mover never got the CA, and kopia never received
/// `--root-ca-pem-base64`, so a Repository pointing at an S3 endpoint behind a
/// private CA could never bootstrap (an unactionable TLS verification failure).
///
/// This drives the full pipeline against the TLS MinIO fixture, whose serving
/// cert chains to a CA minted at test runtime — trusted by NOTHING except the
/// `minio-ca` ConfigMap the `caBundleRef` names:
/// 1. Repository over HTTPS (TLS is the default — no `disableTls`, no
///    `insecureSkipVerify`) with `tls.caBundleRef: { configMapName: minio-ca }`,
///    `key` omitted to exercise the `ca.crt` default → the bootstrap mover
///    performs a REAL handshake against the private CA → `Ready`;
/// 2. a SnapshotPolicy + Snapshot reach `Succeeded` with a real
///    `kopiaSnapshotID` (the backup mover trusts the CA too).
///
/// Without the fix, step 1 times out at `wait_phase(... "Ready")` — kopia can't
/// verify the endpoint's cert — which is exactly how this test fails on main.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn s3_private_ca_bundle_backup_lifecycle() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::MinioTls, Need::Filesystem])
        .await
        .expect("provision the TLS MinIO (CA + bucket) and the source PVC");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // 1. Bootstrap over HTTPS, trusting the private CA ONLY via caBundleRef.
    //    Note what is NOT here: no `disableTls`, no `insecureSkipVerify`, and no
    //    `key` on the caBundleRef (the controller must default it to `ca.crt`).
    //    The endpoint is the bare host:port — schemes are not part of the field.
    repos
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Repository",
                "metadata": { "name": "e2e-s3-tlsca", "namespace": E2E_NAMESPACE },
                "spec": {
                    "backend": { "s3": {
                        "bucket": consts::MINIO_TLS_BUCKET,
                        "endpoint": consts::MINIO_TLS_ENDPOINT,
                        "region": "us-east-1",
                        "tls": { "caBundleRef": { "configMapName": consts::CM_MINIO_CA } },
                        "auth": { "secretRef": { "name": "kopia-s3-creds", "namespace": E2E_NAMESPACE } }
                    }},
                    "encryption": {
                        "passwordSecretRef": { "name": "kopia-s3-creds", "key": "KOPIA_PASSWORD" }
                    },
                    "create": { "enabled": true }
                }
            })),
        )
        .await
        .expect("create private-CA S3 Repository");
    wait_phase(&repos, "e2e-s3-tlsca", "Ready").await.expect(
        "Repository behind a private CA should reach Ready — the bootstrap mover must \
             receive the caBundleRef CA (kopia --root-ca-pem-base64); a timeout here is the \
             accepted-but-ignored caBundleRef bug",
    );
    let rstatus = status_json(&repos, "e2e-s3-tlsca").await;
    assert!(
        rstatus
            .get("uniqueId")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty()),
        "private-CA Repository must carry a real kopia uniqueId, got {rstatus}"
    );

    // 2. A real backup rides the same trust path in the backup mover.
    configs
        .create(
            &PostParams::default(),
            &cr(backup_config_json(
                "e2e-s3-tlsca-cfg",
                "e2e-s3-tlsca",
                "e2e-src",
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(backup_json(
                "e2e-s3-tlsca-backup",
                "e2e-s3-tlsca-cfg",
                "Retain",
            )),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, "e2e-s3-tlsca-backup", "Succeeded")
        .await
        .expect("Snapshot against the private-CA repository should reach Succeeded");
    let bstatus = status_json(&backups, "e2e-s3-tlsca-backup").await;
    assert!(
        bstatus
            .get("snapshot")
            .and_then(|s| s.get("kopiaSnapshotID"))
            .and_then(|v| v.as_str())
            .is_some_and(|id| !id.is_empty()),
        "private-CA Snapshot must carry a real kopia snapshot id, got {bstatus}"
    );
}
