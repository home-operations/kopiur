//! `migrate volsync` (restic mover) and the offline hybrid mode.

use super::*;

/// M6: `migrate volsync` translates a real ReplicationSource into kopiur
/// objects that RECONCILE (the proof: a snapshot through the translated
/// policy succeeds), `--strict` refuses unmappable fields, and
/// `--resolve-secrets --apply` refuses the password placeholder.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_migrate_volsync() {
    use k8s_openapi::api::core::v1::Secret;
    use kube::api::{DynamicObject, GroupVersionKind};
    use kube::discovery::ApiResource;

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + buckets + source PVC");
    let client = world.client().clone();
    ensure_cli_fixtures(&client).await;
    ensure_volsync_crds(&client).await;

    let secrets: Api<Secret> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restic_secret: Secret = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": "volsync-restic", "namespace": E2E_NAMESPACE },
        "stringData": {
            "RESTIC_REPOSITORY": "s3:http://minio.kopiur-e2e.svc.cluster.local:9000/kopiur-cli/volsync",
            "RESTIC_PASSWORD": "old-restic-password",
            "AWS_ACCESS_KEY_ID": "kopiur",
            "AWS_SECRET_ACCESS_KEY": "kopiur-secret"
        }
    }))
    .unwrap();
    let _ = secrets.create(&PostParams::default(), &restic_secret).await;

    let rs_gvk = GroupVersionKind::gvk("volsync.backube", "v1alpha1", "ReplicationSource");
    let rs_api: Api<DynamicObject> = Api::namespaced_with(
        client.clone(),
        E2E_NAMESPACE,
        &ApiResource::from_gvk(&rs_gvk),
    );
    let rs: DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "volsync.backube/v1alpha1",
        "kind": "ReplicationSource",
        "metadata": { "name": "vs-app", "namespace": E2E_NAMESPACE },
        "spec": {
            "sourcePVC": "e2e-src",
            "trigger": { "schedule": "0 3 * * *" },
            "restic": {
                "repository": "volsync-restic",
                "copyMethod": "Direct",
                // `last` is a STRING in the real VolSync CRD (pattern ^\d+$) —
                // the fixture must model the real wire form (regression for the
                // int-typed model that rejected every real-world object).
                "retain": { "daily": 7, "last": "3", "within": "3d" },
                "cacheCapacity": "1Gi",
                "pruneIntervalDays": 7
            }
        }
    }))
    .unwrap();
    let _ = rs_api.create(&PostParams::default(), &rs).await;

    // Rerun hygiene for the objects --apply creates.
    {
        let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        delete_and_wait_gone(&schedules, "vs-app").await;
        delete_and_wait_gone(&policies, "vs-app").await;
        delete_and_wait_gone(&snapshots, "vs-app-migrated").await;
    }

    // --- strict: the `within` field is unmappable → exit 1, nothing emitted.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "migrate",
        "volsync",
        "--repository",
        REPO,
        "--strict",
    ]);
    assert!(!out.success, "--strict must refuse unmappable fields");
    assert!(
        out.stderr.contains("UNMAPPABLE") && out.stderr.contains("retain.within"),
        "{}",
        out.stderr
    );

    // --- translate + apply against the EXISTING repository.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "migrate",
        "volsync",
        "--name",
        "vs-app",
        "--repository",
        REPO,
        "--apply",
    ]);
    assert!(out.success, "migrate --apply failed: {}", out.stderr);
    assert!(
        out.stdout.contains("restic sources: config only"),
        "{}",
        out.stdout
    );
    assert!(
        out.stderr.contains("mapped") && out.stderr.contains("keepLatest"),
        "accounting on stderr: {}",
        out.stderr
    );

    // The translated objects exist and carry the mapped fields.
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policy = policies
        .get("vs-app")
        .await
        .expect("translated policy applied");
    let pv = serde_json::to_value(&policy).unwrap();
    assert_eq!(pv["spec"]["sources"][0]["pvc"]["name"], "e2e-src");
    assert_eq!(pv["spec"]["retention"]["keepLatest"], 3);
    assert_eq!(pv["spec"]["retention"]["keepDaily"], 7);
    assert_eq!(pv["spec"]["mover"]["cache"]["capacity"], "1Gi");
    let schedule = schedules
        .get("vs-app")
        .await
        .expect("translated schedule applied");
    assert_eq!(schedule.spec.schedule.cron, "0 3 * * *");

    // The PROOF the translation works: a snapshot through the translated
    // policy reaches Succeeded against the real repository.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        "vs-app",
        "--name",
        "vs-app-migrated",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(
        out.success,
        "a snapshot through the translated policy must succeed: {}",
        out.stderr
    );

    // --- resolve-secrets: emits Repository + placeholder password; --apply refuses.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "migrate",
        "volsync",
        "--name",
        "vs-app",
        "--resolve-secrets",
    ]);
    assert!(out.success, "{}", out.stderr);
    assert!(
        out.stdout.contains("volsync-restic-kopiur") && out.stdout.contains("REPLACE_ME"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("bucket: kopiur-cli"),
        "RESTIC_REPOSITORY must parse into the backend: {}",
        out.stdout
    );
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "migrate",
        "volsync",
        "--name",
        "vs-app",
        "--resolve-secrets",
        "--apply",
    ]);
    assert!(!out.success, "--apply must refuse REPLACE_ME placeholders");
    assert!(out.stderr.contains("REPLACE_ME"), "{}", out.stderr);
}

/// `migrate volsync` OFFLINE / GitOps mode, hybrid credentials: read the
/// ReplicationSource from a YAML FILE (never applied to the cluster) while
/// fetching its repository Secret from the LIVE cluster, and write one file per
/// source to `--out-dir`. Proves the file-input + live-secret + file-output
/// wiring end-to-end (the pure offline modes are hermetic unit tests).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_migrate_volsync_offline_hybrid() {
    use k8s_openapi::api::core::v1::Secret;
    use kube::api::{Patch, PatchParams};

    const HY_SECRET: &str = "vs-hybrid-secret";
    const HY_RS: &str = "vs-hybrid-app";

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO + buckets");
    let client = world.client().clone();
    ensure_volsync_crds(&client).await;

    // The repository Secret lives in the cluster (as it would after Flux
    // decrypted a SOPS Secret); the ReplicationSource does NOT — it stays a
    // file, the GitOps source of truth.
    let secrets: Api<Secret> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let params = PatchParams::apply("kopiur-e2e").force();
    let secret: Secret = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": HY_SECRET, "namespace": E2E_NAMESPACE },
        "stringData": {
            "KOPIA_REPOSITORY": "s3://kopiur-hybrid",
            "KOPIA_PASSWORD": kopiur_e2e::consts::KOPIA_PASSWORD,
            "AWS_ACCESS_KEY_ID": kopiur_e2e::consts::MINIO_USER,
            "AWS_SECRET_ACCESS_KEY": kopiur_e2e::consts::MINIO_PASS,
            "AWS_S3_ENDPOINT": format!("http://{}", kopiur_e2e::consts::MINIO_ENDPOINT),
            "AWS_REGION": "us-east-1"
        }
    }))
    .unwrap();
    secrets
        .patch(HY_SECRET, &params, &Patch::Apply(&secret))
        .await
        .expect("apply hybrid kopia Secret");

    // Write the ReplicationSource to a file (NOT the cluster).
    let dir = std::env::temp_dir().join("kopiur-e2e-hybrid");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rs_file = dir.join("source.yaml");
    std::fs::write(
        &rs_file,
        format!(
            "\
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: {{ name: {HY_RS}, namespace: {E2E_NAMESPACE} }}
spec:
  sourcePVC: app-data
  trigger: {{ schedule: \"0 3 * * *\" }}
  kopia:
    repository: {HY_SECRET}
"
        ),
    )
    .unwrap();
    let out_dir = dir.join("out");

    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "migrate",
        "volsync",
        "-f",
        rs_file.to_str().unwrap(),
        "--resolve-secrets",
        "--from-cluster-secrets",
        "--out-dir",
        out_dir.to_str().unwrap(),
    ]);
    assert!(out.success, "hybrid migrate failed: {}", out.stderr);

    // _shared.yaml: a Repository adopting the fork repo in place (NO create
    // block, password referenced not copied), built from the LIVE Secret.
    let shared = std::fs::read_to_string(out_dir.join("_shared.yaml")).expect("_shared.yaml");
    assert!(shared.contains("kind: Repository"), "{shared}");
    assert!(shared.contains("bucket: kopiur-hybrid"), "{shared}");
    assert!(shared.contains("passwordSecretRef"), "{shared}");
    assert!(
        !shared.contains("create:"),
        "adopt-in-place: no create block: {shared}"
    );
    assert!(
        !shared.contains(kopiur_e2e::consts::KOPIA_PASSWORD),
        "the password value must never be copied into emitted YAML"
    );

    // One file per source carries the policy/schedule.
    let app =
        std::fs::read_to_string(out_dir.join(format!("{HY_RS}.yaml"))).expect("per-source file");
    assert!(app.contains("kind: SnapshotPolicy"), "{app}");
    assert!(app.contains("kind: SnapshotSchedule"), "{app}");

    let _ = std::fs::remove_dir_all(&dir);
}
