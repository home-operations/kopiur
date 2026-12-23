//! `restore --from-policy` into a created PVC.

use super::*;

/// M3: the restore one-liner end-to-end, against every backend:
/// - S3 repo + `--from-snapshot --create-pvc --wait`: real data round-trips
///   (reader pod proves the seeded bytes);
/// - S3 repo + `--from-policy` (no snapshot id): identity-based resolution now
///   works for object stores — the mover lists/picks "latest" in-Job — and the
///   seeded bytes round-trip (the reported user scenario);
/// - filesystem repo + `--from-policy`: identity-based resolution via the same
///   in-Job mover path;
/// - a missing `--from-snapshot` fails closed → exit 1.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_restore_from_policy_into_created_pvc() {
    use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
    use kopiur_api::Restore;
    use kopiur_e2e::builders;

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + buckets + source PVC");
    let client = world.client().clone();
    ensure_cli_fixtures(&client).await;
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Rerun hygiene: fixed names from a previous (possibly killed) run.
    delete_and_wait_gone(&snapshots, "e2e-cli-restore-src").await;
    delete_and_wait_gone(&snapshots, "e2e-cli-fs-src").await;
    delete_and_wait_gone(&restores, "e2e-cli-restore").await;
    delete_and_wait_gone(&restores, "e2e-cli-restore-fs").await;
    delete_and_wait_gone(&restores, "e2e-cli-restore-miss").await;
    delete_and_wait_gone(&restores, "e2e-cli-restore-s3pol").await;
    delete_and_wait_gone(&pods, "e2e-cli-restored-reader").await;
    delete_and_wait_gone(&pods, "e2e-cli-restored-s3pol-reader").await;
    delete_and_wait_gone(&pvcs, "e2e-cli-restored").await;
    delete_and_wait_gone(&pvcs, "e2e-cli-restored-fs").await;
    delete_and_wait_gone(&pvcs, "e2e-cli-restored-s3pol").await;

    // A fresh snapshot of e2e-src (seeded with known bytes by node-seed).
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        POLICY,
        "--name",
        "e2e-cli-restore-src",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(out.success, "snapshot for restore failed: {}", out.stderr);

    // The one-liner under test: snapshot source × created-PVC target (S3).
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "restore",
        "--from-snapshot",
        "e2e-cli-restore-src",
        "--create-pvc",
        "e2e-cli-restored",
        "--size",
        "1Gi",
        "--name",
        "e2e-cli-restore",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(
        out.success,
        "restore --wait failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(
        out.stderr
            .contains("restore.kopiur.home-operations.com/e2e-cli-restore created"),
        "creation line on stderr: {}",
        out.stderr
    );
    assert!(
        out.stdout
            .contains("restore e2e-cli-restore completed: kopia id "),
        "completion summary with the pinned kopia id: {}",
        out.stdout
    );

    // The data round-tripped: a reader pod greps the seeded bytes out of the
    // operator-created PVC.
    let reader = builders::one_shot_pod(
        E2E_NAMESPACE,
        "e2e-cli-restored-reader",
        &[
            "sh",
            "-c",
            "grep -q 'hello kopiur e2e' /restore/a.txt && grep -q 'nested data' /restore/sub/b.txt",
        ],
        &[("e2e-cli-restored", "/restore")],
    );
    pods.create(&PostParams::default(), &reader)
        .await
        .expect("create reader pod");
    kopiur_e2e::wait::pod_succeeded(&client, E2E_NAMESPACE, "e2e-cli-restored-reader")
        .await
        .expect("restored PVC must contain the seeded bytes");

    // --- fromPolicy (identity-based) resolution: filesystem repo only — the
    // operator's in-process snapshot listing doesn't support object stores.
    let fs_repo = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-cli-fs", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": { "passwordSecretRef": { "name": "kopia-creds", "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    });
    let fs_policy = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-cli-fs-pol", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-cli-fs" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct"
        }
    });
    let repos: Api<kopiur_api::Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos.create(&PostParams::default(), &cr(fs_repo)).await;
    wait_phase(&repos, "e2e-cli-fs", "Ready")
        .await
        .expect("filesystem repository Ready");
    let _ = policies
        .create(&PostParams::default(), &cr(fs_policy))
        .await;

    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        "e2e-cli-fs-pol",
        "--name",
        "e2e-cli-fs-src",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(out.success, "fs snapshot failed: {}", out.stderr);

    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "restore",
        "--from-policy",
        "e2e-cli-fs-pol",
        "--create-pvc",
        "e2e-cli-restored-fs",
        "--size",
        "1Gi",
        "--name",
        "e2e-cli-restore-fs",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(
        out.success,
        "restore --from-policy (filesystem) failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout
            .contains("restore e2e-cli-restore-fs completed: kopia id "),
        "fromPolicy completion summary: {}",
        out.stdout
    );

    // --- fromPolicy against the S3 repo (the reported user scenario): no snapshot
    // id given, so the mover resolves "latest" by identity in-Job — which only
    // worked for filesystem before. `POLICY` (S3) already produced
    // `e2e-cli-restore-src` above, so this resolves to it and the seeded bytes
    // round-trip through a freshly created PVC.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "restore",
        "--from-policy",
        POLICY,
        "--create-pvc",
        "e2e-cli-restored-s3pol",
        "--size",
        "1Gi",
        "--name",
        "e2e-cli-restore-s3pol",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(
        out.success,
        "restore --from-policy (S3) failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout
            .contains("restore e2e-cli-restore-s3pol completed: kopia id "),
        "S3 fromPolicy completion summary: {}",
        out.stdout
    );
    let reader = builders::one_shot_pod(
        E2E_NAMESPACE,
        "e2e-cli-restored-s3pol-reader",
        &[
            "sh",
            "-c",
            "grep -q 'hello kopiur e2e' /restore/a.txt && grep -q 'nested data' /restore/sub/b.txt",
        ],
        &[("e2e-cli-restored-s3pol", "/restore")],
    );
    pods.create(&PostParams::default(), &reader)
        .await
        .expect("create S3 fromPolicy reader pod");
    kopiur_e2e::wait::pod_succeeded(&client, E2E_NAMESPACE, "e2e-cli-restored-s3pol-reader")
        .await
        .expect("S3 fromPolicy-restored PVC must contain the seeded bytes");

    // #401 regression guard: the in-Job resolver's `status.resolved` read must
    // be authorized under the chart's REAL mover RBAC. Before the fix the mover
    // GETted the base `restores` resource (granted nowhere), so every in-Job
    // resolution warned `status.resolved read failed ... Forbidden` and a Job
    // retry could never reuse the pinned snapshot. The mover pods persist —
    // restore Jobs set no TTL and are owner-GC'd only with the Restore CR,
    // which this test leaves in place — so their logs are the observable
    // contract. `backoffLimit` is 2, so assert across EVERY pod of the Job, and
    // require at least one so the check can never pass vacuously.
    let mover_pods = pods
        .list(&ListParams::default().labels("batch.kubernetes.io/job-name=e2e-cli-restore-s3pol"))
        .await
        .expect("list S3 fromPolicy mover pods");
    assert!(
        !mover_pods.items.is_empty(),
        "no mover pod found for Job e2e-cli-restore-s3pol; the #401 log guard would be vacuous"
    );
    for pod in &mover_pods.items {
        let pod_name = pod.metadata.name.as_deref().expect("pod has a name");
        let logs = kopiur_e2e::wait::pod_logs(&client, E2E_NAMESPACE, pod_name)
            .await
            .unwrap_or_else(|e| panic!("fetch mover pod {pod_name} logs: {e}"));
        assert!(
            !logs.contains("status.resolved read failed"),
            "#401 regression: mover pod {pod_name} could not read status.resolved under the \
             chart's mover RBAC; logs:\n{logs}"
        );
    }

    // Restore error path: a snapshotRef that doesn't exist fails closed
    // (onMissingSnapshot defaults to Fail for explicit sources) → exit 1.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "restore",
        "--from-snapshot",
        "no-such-snapshot",
        "--to-pvc",
        "e2e-cli-restored",
        "--name",
        "e2e-cli-restore-miss",
        "--wait-timeout",
        "10s",
        "--wait",
        "--timeout",
        "4m",
    ]);
    assert!(!out.success, "missing snapshot must fail the restore");
    assert_eq!(out.code, Some(1), "stderr={}", out.stderr);
    assert!(
        out.stderr.contains("restore e2e-cli-restore-miss failed"),
        "failure summary on stderr: {}",
        out.stderr
    );
    let _ = restores
        .delete("e2e-cli-restore-miss", &DeleteParams::default())
        .await;
}

/// #887 regression, the reporter's exact flow: `kubectl kopiur restore
/// --from-snapshot <replicated-copy-shaped name>` WITHOUT `--name`. The default
/// name `restore-<source>-<ts>` was 67 characters, the mover Job was rejected
/// and the Restore hung in `Resolving` until `--wait` timed out. The CLI now
/// bounds the default name to 57 characters and the restore completes.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_restore_without_name_from_a_long_snapshot_name_completes() {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    use kopiur_api::Restore;

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + buckets + source PVC");
    let client = world.client().clone();
    ensure_cli_fixtures(&client).await;
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // A 44-char name shaped like a SnapshotReplication copy
    // (`<replication>-copy-<hash>-<hash>`), as in the report.
    let source = "e2e-cli-to-r2-copy-708106a99fb1e68b-88a67726";
    assert_eq!(source.len(), 44);
    let target = "e2e-cli-restored-long";
    delete_and_wait_gone(&snapshots, source).await;
    delete_and_wait_gone(&pvcs, target).await;

    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        POLICY,
        "--name",
        source,
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(out.success, "snapshot for restore failed: {}", out.stderr);

    // No `--name`: the default is derived from the long source.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "restore",
        "--from-snapshot",
        source,
        "--create-pvc",
        target,
        "--size",
        "1Gi",
        "--wait",
        "--timeout",
        "5m",
    ]);
    // The created name, from `restore.kopiur.home-operations.com/<name> created`.
    let created = out
        .stderr
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("restore.kopiur.home-operations.com/")
                .and_then(|rest| rest.strip_suffix(" created"))
        })
        .map(str::to_string)
        .unwrap_or_else(|| panic!("no creation line on stderr: {}", out.stderr));
    assert!(
        out.success,
        "a no-`--name` restore from a long snapshot name must complete (#887): \
         restore={created} stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(
        created.len() <= kopiur_api::consts::JOB_NAME_MAX,
        "the default Restore name is bounded: {created} ({} chars)",
        created.len()
    );
    assert!(
        created.starts_with("restore-e2e-cli-to-r2-copy-"),
        "{created}"
    );
    assert!(
        out.stdout
            .contains(&format!("restore {created} completed: kopia id ")),
        "completion summary: {}",
        out.stdout
    );

    let _ = restores.delete(&created, &DeleteParams::default()).await;
    delete_and_wait_gone(&snapshots, source).await;
    // `--create-pvc` made the target; nothing owns it, so it is removed here
    // as well as at the top (where it covers a killed run).
    delete_and_wait_gone(&pvcs, target).await;
}
