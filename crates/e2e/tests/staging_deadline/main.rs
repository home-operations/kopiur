//! e2e: the staging deadline — transient VolumeSnapshot errors never terminally
//! fail a backup (issue #198); only `spec.staging.timeout` does.
//!
//! Two scenarios, both driven by **deterministic VolumeSnapshot status injection**:
//! the tests scale `kube-system/snapshot-controller` to 0 (it is the only writer of
//! VolumeSnapshot `.status`; the CSI hostpath sidecars only write content/PVC state),
//! own the VS status themselves, and restore the controller afterwards. The e2e
//! harness runs test binaries with `--test-threads=1`, so the scale-down window
//! cannot race other tests.
//!
//! 1. **Recover** (the #198 regression): the operator observes an injected,
//!    transient snapshot-controller error (`409 Conflict` text) on the staged
//!    VolumeSnapshot and must keep the `Snapshot` `Pending` (`SourceStaged=False`,
//!    reason `WaitingForVolumeSnapshot`); when the VS then becomes `readyToUse`,
//!    staging recovers (`SourceStaged=True`). Pre-fix code stamped a terminal
//!    `Failed` on first sight of the error, so this scenario times out on it.
//! 2. **Bounded failure**: with `staging: {timeout: "30s"}` and a persistently
//!    erroring, never-ready VS, the `Snapshot` goes terminally `Failed` with reason
//!    `VolumeSnapshotFailed`, `Stalled=True`, NO mover Job, a specific Warning
//!    Event — and NO misleading `InvalidSpec` Event (issue #198 defect 3).
//!
//! Requires the CSI snapshot stack (`mise run //crates/e2e:snapshot-stack`) like
//! `copy_methods.rs`. Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; skips
//! gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;
use common::*;

use anyhow::{Context as _, bail, ensure};
use kube::Api;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use k8s_openapi::api::events::v1::Event;
use k8s_openapi::api::storage::v1::StorageClass;
use kopiur_api::{Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod deadline;
mod transient_recovery;

/// The storage class the `snapshot-stack` mise task installs (see `copy_methods.rs`).
const CSI_STORAGE_CLASS: &str = "csi-hostpath-sc";
/// Where the snapshot-stack task installs the snapshot-controller Helm release.
const SNAPSHOT_CONTROLLER_NS: &str = "kube-system";
const SNAPSHOT_CONTROLLER: &str = "snapshot-controller";
/// The exact transient error external-snapshotter reports during its benign
/// finalizer-add retry loop — the real-world trigger of issue #198.
const TRANSIENT_409: &str = "Failed to create snapshot content with error snapshot \
    controller failed to update karakeep-data on API server: Operation cannot be \
    fulfilled on persistentvolumeclaims \"karakeep-data\": the object has been \
    modified; please apply your changes to the latest version and try again";

fn volume_snapshots(client: &kube::Client) -> Api<DynamicObject> {
    let ar = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("snapshot.storage.k8s.io", "v1", "VolumeSnapshot"),
        "volumesnapshots",
    );
    Api::namespaced_with(client.clone(), E2E_NAMESPACE, &ar)
}

/// Scale the snapshot-controller Deployment and wait until its pods match: for 0,
/// until no pods remain (so nothing can race the test's VS status writes); for >0,
/// until the Deployment reports ready (so later tests get a working stack back).
async fn scale_snapshot_controller(client: &kube::Client, replicas: i32) -> anyhow::Result<()> {
    let deploys: Api<Deployment> = Api::namespaced(client.clone(), SNAPSHOT_CONTROLLER_NS);
    deploys
        .patch(
            SNAPSHOT_CONTROLLER,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "replicas": replicas } })),
        )
        .await
        .context("scale snapshot-controller")?;
    let pods: Api<Pod> = Api::namespaced(client.clone(), SNAPSHOT_CONTROLLER_NS);
    wait_until(
        &format!("snapshot-controller at {replicas} replicas"),
        default_timeout(),
        poll_interval(),
        || async {
            let running = pods
                .list(&ListParams::default().labels("app.kubernetes.io/name=snapshot-controller"))
                .await?
                .items
                .len() as i32;
            if replicas == 0 {
                Ok((running == 0).then_some(()))
            } else {
                let ready = deploys
                    .get_opt(SNAPSHOT_CONTROLLER)
                    .await?
                    .and_then(|d| d.status)
                    .and_then(|s| s.ready_replicas)
                    .unwrap_or(0);
                Ok((ready >= replicas).then_some(()))
            }
        },
    )
    .await
}

/// Provision the per-scenario fixtures: a Repository over `subpath`, a CSI source
/// PVC (`WaitForFirstConsumer`; binding is NOT needed for staging), the policy
/// (`copyMethod: Snapshot` + `extra_policy_spec`), and the Snapshot CR. Runs INSIDE
/// the snapshot-controller scale-down window (so the operator's VolumeSnapshot is
/// born into a quiesced world and can never race the real controller), hence
/// Result-returning — the caller restores the controller on every exit path.
async fn setup_scenario(
    client: &kube::Client,
    prefix: &str,
    subpath: &str,
    extra_policy_spec: serde_json::Value,
) -> anyhow::Result<()> {
    ensure_repo(client, subpath).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                &format!("{prefix}-repo"),
                subpath,
                serde_json::json!({}),
            )),
        )
        .await
        .context("create Repository")?;
    pvcs.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": { "name": format!("{prefix}-src-pvc"), "namespace": E2E_NAMESPACE },
            "spec": {
                "accessModes": ["ReadWriteOnce"],
                "storageClassName": CSI_STORAGE_CLASS,
                "resources": { "requests": { "storage": "64Mi" } },
            },
        })),
    )
    .await
    .context("create CSI source PVC")?;
    // Merge the scenario's extra fields into the base spec fragment by hand:
    // `merge_spec` expects a FULL manifest (it writes into `base["spec"]`) and would
    // silently drop fields merged into a bare spec fragment like this one.
    let mut policy_spec = serde_json::json!({
        "copyMethod": "Snapshot",
        "sources": [ { "pvc": { "name": format!("{prefix}-src-pvc") } } ],
    });
    if let (Some(base), serde_json::Value::Object(more)) =
        (policy_spec.as_object_mut(), extra_policy_spec)
    {
        base.extend(more);
    }
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                &format!("{prefix}-policy"),
                "Repository",
                &format!("{prefix}-repo"),
                policy_spec,
            )),
        )
        .await
        .context("create SnapshotPolicy")?;
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                prefix,
                &format!("{prefix}-policy"),
                serde_json::json!({}),
            )),
        )
        .await
        .context("create Snapshot")?;
    Ok(())
}

/// Best-effort teardown of everything `setup_scenario` created.
async fn teardown_scenario(client: &kube::Client, prefix: &str) {
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = backups.delete(prefix, &DeleteParams::default()).await;
    let _ = policies
        .delete(&format!("{prefix}-policy"), &DeleteParams::default())
        .await;
    let _ = repos
        .delete(&format!("{prefix}-repo"), &DeleteParams::default())
        .await;
    let _ = pvcs
        .delete(&format!("{prefix}-src-pvc"), &DeleteParams::default())
        .await;
}

/// Wait for the operator-created VolumeSnapshot (`<snapshot>-snap`), then inject a
/// status via the status subresource (the snapshot-controller is scaled down, so the
/// injected status is stable until the test changes it).
async fn inject_vs_status(
    vs_api: &Api<DynamicObject>,
    vs_name: &str,
    status: serde_json::Value,
) -> anyhow::Result<()> {
    wait_until(
        &format!("VolumeSnapshot {vs_name} created by the operator"),
        default_timeout(),
        poll_interval(),
        || async { Ok(vs_api.get_opt(vs_name).await?.map(|_| ())) },
    )
    .await?;
    vs_api
        .patch_status(
            vs_name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "status": status })),
        )
        .await
        .context("patch VolumeSnapshot status")?;
    Ok(())
}

/// Assert the CSI snapshot stack is installed (hard requirement, mirrors
/// `copy_methods.rs`): these scenarios need the VS CRDs + the hostpath driver.
async fn require_snapshot_stack(client: &kube::Client) {
    let scs: Api<StorageClass> = Api::all(client.clone());
    assert!(
        scs.get_opt(CSI_STORAGE_CLASS)
            .await
            .expect("list storageclasses")
            .is_some(),
        "storageclass {CSI_STORAGE_CLASS} not found — run `mise run //crates/e2e:snapshot-stack` \
         (or set KOPIUR_E2E_SKIP_SNAPSHOT_STACK=1 only for shards excluding this file)"
    );
}
