//! `snapshot now --wait`, its logs, and how a failure is reported.

use super::*;

/// A recipe poisoned with an unknown kopia flag: the mover's policy-set step
/// fails deterministically ("unknown long flag"), giving the CLI's failure
/// path a real Failed snapshot to report. Same injection as
/// `terminal_failure::failed_mover_writes_log_tail_and_failure_block`.
fn poisoned_policy_json() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-cli-badpol", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "extraArgs": ["--kopiur-e2e-bogus-flag"]
        }
    })
}

#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_snapshot_now_wait_logs_and_failure() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + buckets + source PVC");
    let client = world.client().clone();
    ensure_cli_fixtures(&client).await;
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    // Rerun-on-dirty-cluster hygiene: the fixed names must not collide.
    delete_and_wait_gone(&snapshots, "e2e-cli-manual").await;
    delete_and_wait_gone(&snapshots, "e2e-cli-fail").await;

    // --- Happy path: snapshot now --logs (implies --wait) runs the policy,
    // STREAMS the mover's logs (regression guard: streaming must survive the
    // pod's ContainerCreating window), and reports stats.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        POLICY,
        "--name",
        "e2e-cli-manual",
        "--tag",
        "reason=e2e",
        "--logs",
        "--timeout",
        "5m",
    ]);
    assert!(
        out.success,
        "snapshot now --wait failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(
        out.stderr
            .contains("snapshot.kopiur.home-operations.com/e2e-cli-manual created"),
        "creation line goes to stderr while waiting: {}",
        out.stderr
    );
    assert!(
        out.stdout
            .contains("snapshot e2e-cli-manual succeeded: kopia id "),
        "success summary with real kopia id: {}",
        out.stdout
    );

    // The CR is a real manual snapshot: origin label + tag + policyRef landed.
    let created = snapshots
        .get("e2e-cli-manual")
        .await
        .expect("created Snapshot exists");
    let v = serde_json::to_value(&created).unwrap();
    assert_eq!(
        v["metadata"]["labels"]["kopiur.home-operations.com/origin"],
        "manual"
    );
    assert_eq!(v["spec"]["tags"]["reason"], "e2e");
    assert_eq!(v["status"]["origin"], "manual");

    // …and `snapshots list --origin manual` shows it.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshots",
        "list",
        "--origin",
        "manual",
    ]);
    assert!(
        out.stdout.contains("e2e-cli-manual"),
        "manual snapshot listed: {}",
        out.stdout
    );

    // --- logs: real mover output for the finished snapshot.
    let out = run_cli(&["-n", E2E_NAMESPACE, "logs", "snapshot", "e2e-cli-manual"]);
    assert!(out.success, "logs failed: stderr={}", out.stderr);
    assert!(
        out.stdout.contains("kopiur_mover") || out.stdout.contains("no longer exist"),
        "logs show real mover output (or the honest GC fallback): {}",
        out.stdout
    );

    // --- Failure path: a poisoned policy ends Failed; the CLI exits 1 with detail.
    let _ = policies
        .create(&PostParams::default(), &cr(poisoned_policy_json()))
        .await;
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        "e2e-cli-badpol",
        "--name",
        "e2e-cli-fail",
        "--backoff-limit",
        "0",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(!out.success, "a Failed snapshot must exit non-zero");
    assert_eq!(out.code, Some(1), "stderr={}", out.stderr);
    assert!(
        out.stderr.contains("snapshot e2e-cli-fail failed"),
        "failure summary on stderr: {}",
        out.stderr
    );

    // --- Preflight: a missing policy is an actionable error, no CR created.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        "no-such-policy",
    ]);
    assert!(!out.success);
    assert!(
        out.stderr.contains("\"no-such-policy\" not found"),
        "stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr.contains("kubectl get snapshotpolicies"),
        "stderr: {}",
        out.stderr
    );
}
