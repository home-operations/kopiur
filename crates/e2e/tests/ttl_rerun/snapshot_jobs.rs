//! A finished `Snapshot` is not re-run after its Job is TTL-reaped.

use super::*;

// ---------------------------------------------------------------------------
// 1. Snapshot: a Succeeded backup must never re-run.
// ---------------------------------------------------------------------------

/// The live-cluster bug verbatim: a `Succeeded` Snapshot's mover Job is reaped
/// by its TTL, the deletion event re-triggers the reconciler (Snapshot `.owns()`
/// its Job), and the buggy reconciler — keying on Job existence, not phase —
/// minted a fresh Job and re-ran the whole backup. Every TTL period. Forever.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn succeeded_snapshot_is_not_rerun_after_its_job_is_ttl_reaped() {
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
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-ttl-repo", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": { "passwordSecretRef": { "name": CREDS_SECRET, "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    });
    let _ = repos.create(&PostParams::default(), &cr(repo)).await;
    wait_phase(&repos, "e2e-ttl-repo", "Ready")
        .await
        .expect("repository should reach Ready");

    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-ttl-cfg", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-ttl-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            // Tiny TTL: the finished mover Job is reaped in-test.
            "mover": { "ttlSecondsAfterFinished": JOB_TTL_SECONDS }
        }
    });
    let _ = configs.create(&PostParams::default(), &cr(cfg)).await;

    let backup = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "e2e-ttl-backup", "namespace": E2E_NAMESPACE },
        "spec": { "policyRef": { "name": "e2e-ttl-cfg" }, "deletionPolicy": "Retain" }
    });
    recreate(&backups, &cr(backup)).await;
    wait_phase(&backups, "e2e-ttl-backup", "Succeeded")
        .await
        .expect("Snapshot should reach Succeeded");

    // Pin the result the re-run would overwrite.
    let before = status_json(&backups, "e2e-ttl-backup").await;
    let snapshot_id = before
        .pointer("/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .expect("Succeeded Snapshot must carry a kopia snapshot id")
        .to_string();
    let end_time = before
        .pointer("/timing/endTime")
        .and_then(|v| v.as_str())
        .expect("Succeeded Snapshot must carry timing.endTime")
        .to_string();

    // The TTL reaps the finished Job; the deletion event hits the reconciler.
    wait_job_reaped(&jobs, "e2e-ttl-backup").await;

    // THE assertion: the backup must NOT run again.
    assert_job_stays_gone(
        &jobs,
        "e2e-ttl-backup",
        "waiting after the Snapshot Job reap",
    )
    .await;

    let after = status_json(&backups, "e2e-ttl-backup").await;
    assert_eq!(
        after.get("phase").and_then(|p| p.as_str()),
        Some("Succeeded"),
        "phase must stay Succeeded after the Job reap"
    );
    assert_eq!(
        after
            .pointer("/snapshot/kopiaSnapshotID")
            .and_then(|v| v.as_str()),
        Some(snapshot_id.as_str()),
        "kopiaSnapshotID must not be overwritten by a re-run"
    );
    assert_eq!(
        after.pointer("/timing/endTime").and_then(|v| v.as_str()),
        Some(end_time.as_str()),
        "timing.endTime must not move (a re-run rewrites it)"
    );
}

// ---------------------------------------------------------------------------
// 2. Snapshot: a Failed backup is terminal — no TTL-driven retry loop.
// ---------------------------------------------------------------------------

/// `Failed` is terminal until the spec changes (ADR: Failed → kstatus Stalled).
/// On the buggy code the reaped Job was re-created and the doomed backup
/// re-ran — and re-failed — every TTL period.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn failed_snapshot_is_not_retried_after_its_job_is_ttl_reaped() {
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
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-ttl-fail-repo", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": { "passwordSecretRef": { "name": CREDS_SECRET, "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    });
    let _ = repos.create(&PostParams::default(), &cr(repo)).await;
    wait_phase(&repos, "e2e-ttl-fail-repo", "Ready")
        .await
        .expect("repository should reach Ready");

    // Deterministic mover failure: an unknown kopia flag (terminal_failure.rs's
    // injection), one attempt only.
    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-ttl-fail-cfg", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-ttl-fail-repo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "extraArgs": ["--kopiur-e2e-bogus-flag"],
            "mover": { "ttlSecondsAfterFinished": JOB_TTL_SECONDS }
        }
    });
    let _ = configs.create(&PostParams::default(), &cr(cfg)).await;

    let backup = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "e2e-ttl-fail", "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": "e2e-ttl-fail-cfg" },
            "deletionPolicy": "Retain",
            "failurePolicy": { "backoffLimit": 0 }
        }
    });
    recreate(&backups, &cr(backup)).await;
    wait_phase(&backups, "e2e-ttl-fail", "Failed")
        .await
        .expect("poisoned Snapshot should end Failed");

    wait_job_reaped(&jobs, "e2e-ttl-fail").await;
    assert_job_stays_gone(
        &jobs,
        "e2e-ttl-fail",
        "waiting after the failed-Snapshot Job reap",
    )
    .await;

    let after = status_json(&backups, "e2e-ttl-fail").await;
    assert_eq!(
        after.get("phase").and_then(|p| p.as_str()),
        Some("Failed"),
        "phase must stay Failed — a terminal failure is not a retry loop"
    );
}
