//! Restore-focused end-to-end scenarios — its own e2e shard (`bins: "restore"`).
//!
//! These exercise the `Restore` mover surface that reached parity with a backup's:
//! `spec.mover.securityContext` (UID/GID), `inheritSecurityContextFrom`,
//! `spec.mover.cache` (ephemeral + persistent volumes), `spec.failurePolicy`, and
//! the privileged-mover namespace gate. Each asserts on the **restore mover `Job`'s
//! pod template** (and provisioned PVCs) the controller produces, so they prove the
//! settings reach the run rather than being silently dropped (the original bug:
//! "the restore mover had no UID control").
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; skip gracefully with no cluster.
//! Driven by `mise run //crates/e2e:test` (Filesystem fixtures only — no object
//! store). All restores reuse a single seed Snapshot in the operator namespace.

#![cfg(all(unix, feature = "e2e"))]

// The shared e2e helpers live in the library (`kopiur_e2e::common`).
use kopiur_e2e::common;
use kopiur_e2e::common::{condition_field, cr, status_json, wait_condition, wait_phase};

use kube::api::{DeleteParams, Patch, PatchParams, PostParams};
use kube::{Api, Client};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};

use kopiur_api::{ClusterRepository, Repository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, annotate_namespace, default_timeout, ensure_namespace,
    poll_interval, wait_until,
};

mod from_policy;
mod job_shape_and_status;
mod missing_snapshot;
mod mover_security;
mod parking;
mod partial;
mod recorded_identity;
mod wait_window;

/// Wait until the restore mover `Job` named `name` exists, returning it. The Job is
/// created with its full pod template before the mover runs, so assertions on the
/// template don't need the restore to complete (its target PVC may never bind).
async fn wait_for_job(jobs: &Api<Job>, name: &str) -> Job {
    wait_until(
        &format!("mover Job {name} created"),
        default_timeout(),
        poll_interval(),
        || async { jobs.get_opt(name).await },
    )
    .await
    .unwrap_or_else(|_| panic!("mover Job {name} should be created"))
}

/// The mover container's `runAsUser` from a Job's pod template (`None` if unset).
fn job_run_as_user(job: &Job) -> Option<i64> {
    job.spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.containers.first())
        .and_then(|c| c.security_context.as_ref())
        .and_then(|sc| sc.run_as_user)
}

fn repository_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": { "passwordSecretRef": { "name": "kopia-creds", "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    })
}

const SEED_REPO: &str = "e2e-r-repo";
const SEED_CFG: &str = "e2e-r-cfg";
const SEED_BACKUP: &str = "e2e-r-seed";

/// Ensure a single Repository + SnapshotPolicy + Snapshot exist and the Snapshot has
/// `Succeeded` (a real snapshot to restore from). Idempotent so every restore test
/// can call it; the restores reference `SEED_BACKUP` cross-resource.
async fn ensure_seed_backup(client: &Client) {
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    if repos.get_opt(SEED_REPO).await.ok().flatten().is_none() {
        let _ = repos
            .create(&PostParams::default(), &cr(repository_json(SEED_REPO)))
            .await;
    }
    wait_phase(&repos, SEED_REPO, "Ready")
        .await
        .expect("seed Repository should reach Ready");

    if configs.get_opt(SEED_CFG).await.ok().flatten().is_none() {
        let cfg = serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "metadata": { "name": SEED_CFG, "namespace": E2E_NAMESPACE },
            "spec": {
                "repository": { "kind": "Repository", "name": SEED_REPO },
                "sources": [ { "pvc": { "name": "e2e-src" } } ],
                // e2e-src is a statically-provisioned (non-CSI) hostPath PVC;
                // copyMethod now defaults to Snapshot, which would fail preflight.
                "copyMethod": "Direct",
                "retention": { "keepLatest": 5 }
            }
        });
        let _ = configs.create(&PostParams::default(), &cr(cfg)).await;
    }
    if backups.get_opt(SEED_BACKUP).await.ok().flatten().is_none() {
        let backup = serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": { "name": SEED_BACKUP, "namespace": E2E_NAMESPACE },
            "spec": { "policyRef": { "name": SEED_CFG }, "deletionPolicy": "Retain" }
        });
        let _ = backups.create(&PostParams::default(), &cr(backup)).await;
    }
    wait_phase(&backups, SEED_BACKUP, "Succeeded")
        .await
        .expect("seed Snapshot should reach Succeeded with a snapshot");
}

/// A Restore referencing the seed backup, writing into a fresh target PVC, with the
/// given extra `spec` fields merged in (mover/cache/failurePolicy).
fn restore_json(name: &str, extra_spec: serde_json::Value) -> serde_json::Value {
    let mut spec = serde_json::json!({
        "repository": { "kind": "Repository", "name": SEED_REPO },
        "source": { "snapshotRef": { "name": SEED_BACKUP } },
        "target": { "pvc": { "name": format!("{name}-dst"), "capacity": "1Gi", "accessModes": ["ReadWriteOnce"] } }
    });
    let (serde_json::Value::Object(base), serde_json::Value::Object(more)) =
        (&mut spec, extra_spec)
    else {
        panic!("specs must be objects");
    };
    base.extend(more);
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": spec
    })
}

async fn cleanup_restore(restores: &Api<Restore>, name: &str) {
    let _ = restores.delete(name, &DeleteParams::default()).await;
}

// --- #380: the `waitTimeout` window opens when the restore can first PROCEED ---

/// Isolated repo for the wait-anchor scenario: it is created **suspended** (cold — never
/// connected, so `status.phase` never reaches `Ready`) and released mid-test, which no
/// other scenario can tolerate on a shared repository. Subpath in `consts::REPO_SUBPATHS`
/// + the mise node-seed list (LOCKSTEP).
const WA_SUBPATH: &str = "waitanchor";
/// The `waitTimeout` window under test, in seconds — the ONE literal this scenario's three
/// time values derive from (`spec.policy.waitTimeout`, the parked sleep, and the
/// "opened well after creation" bound), so they cannot drift apart.
///
/// Sized for the slow half of the scenario, not the fast half: once the repository is
/// released, the seed Snapshot is gated on that SAME repository, so its mover Job only
/// starts once the repo is Ready — the same instant the restore's window opens. The window
/// must comfortably cover a cold kind Job (schedule + kopia snapshot + status write) so a
/// slow node cannot turn the assertion into a false negative. The scenario itself only
/// needs `window < park`, which [`WA_PARK_SECS`] guarantees.
const WA_WINDOW_SECS: u64 = 180;
/// How long the restore stays parked on the readiness gate. Strictly greater than
/// [`WA_WINDOW_SECS`], so a creation-anchored window (the bug) is definitively spent by the
/// time the repository is released.
const WA_PARK_SECS: u64 = WA_WINDOW_SECS + 15;
