//! e2e: `copyMethod` — CSI snapshot/clone staging vs. direct (ADR §3.3).
//!
//! Two scenarios:
//!
//! 1. **Fail-loud** (always runs): `copyMethod: Snapshot` over a source PVC that is NOT
//!    CSI-provisioned (the static hostPath `e2e-src`) must FAIL with an actionable
//!    `SourceStaged=False` condition — never silently fall back to a live read.
//! 2. **Stage + cleanup**: `copyMethod: Snapshot` over a CSI-provisioned PVC creates a
//!    VolumeSnapshot + staged PVC, the mover reads the stage, the Snapshot Succeeds, and
//!    the staged objects are reaped. The harness installs the CSI snapshot stack (the
//!    `snapshot-stack` mise task), so this is a hard requirement.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

mod common;
use common::*;

use kube::Api;
use kube::api::{DeleteParams, PostParams};
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use k8s_openapi::api::storage::v1::StorageClass;
use kopiur_api::{Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

/// The storage class + snapshot class the `snapshot-stack` mise task installs.
const CSI_STORAGE_CLASS: &str = "csi-hostpath-sc";
/// The upstream `VolumeSnapshotClass` fetched by the `snapshot-manifests` mise task
/// (driver `hostpath.csi.k8s.io`, annotated as the cluster default).
const CSI_SNAPSHOT_CLASS: &str = "csi-hostpath-snapclass";

fn volume_snapshots(client: &kube::Client) -> Api<DynamicObject> {
    let ar = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("snapshot.storage.k8s.io", "v1", "VolumeSnapshot"),
        "volumesnapshots",
    );
    Api::namespaced_with(client.clone(), E2E_NAMESPACE, &ar)
}

/// FAIL-LOUD: a `Snapshot`-mode backup of a non-CSI (static hostPath) source PVC must
/// fail with an actionable `SourceStaged=False` condition, not silently read the live
/// volume. Always runs (no CSI stack needed) — guards the headline reliability promise.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn snapshot_mode_on_non_csi_source_fails_with_actionable_condition() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_repo(&client, "copymethod").await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                "e2e-cm-repo",
                "copymethod",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Repository");
    // copyMethod: Snapshot over the shared static hostPath `e2e-src` PVC (storageClassName
    // "" → no CSI provisioner → cannot be snapshotted).
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-cm-policy",
                "Repository",
                "e2e-cm-repo",
                serde_json::json!({ "copyMethod": "Snapshot" }),
            )),
        )
        .await
        .expect("create SnapshotPolicy (copyMethod: Snapshot)");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-cm-backup",
                "e2e-cm-policy",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot");

    // The staging preflight fails with a clear, actionable reason, and the Snapshot is
    // Failed — it never created a mover Job reading the live volume.
    let cond = wait_condition(&backups, "e2e-cm-backup", "SourceStaged", "False")
        .await
        .expect("SourceStaged=False condition");
    let reason = cond
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or_default();
    assert_eq!(
        reason, "SourceNotCSIProvisioned",
        "expected an actionable non-CSI reason; condition was {cond:?}"
    );
    let msg = cond
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or_default();
    assert!(
        msg.contains("copyMethod: Direct"),
        "message should offer the Direct fallback: {msg}"
    );
    wait_phase(&backups, "e2e-cm-backup", "Failed")
        .await
        .expect("Snapshot reaches Failed");

    // No mover Job was created (staging failed before the Job).
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    assert!(
        jobs.get_opt("e2e-cm-backup")
            .await
            .expect("get job")
            .is_none(),
        "no mover Job should exist for a staging-failed backup"
    );

    let _ = backups
        .delete("e2e-cm-backup", &DeleteParams::default())
        .await;
    let _ = policies
        .delete("e2e-cm-policy", &DeleteParams::default())
        .await;
    let _ = repos.delete("e2e-cm-repo", &DeleteParams::default()).await;
}

/// STAGE + CLEANUP: `copyMethod: Snapshot` over a CSI-provisioned PVC creates a
/// VolumeSnapshot + staged PVC, the mover reads the stage, the Snapshot Succeeds, and
/// the staged objects are reaped. The harness installs the CSI snapshot stack
/// (`mise run //crates/e2e:snapshot-stack`), so this is a hard requirement.
#[tokio::test]
#[ignore = "requires the e2e harness + the CSI snapshot stack (mise run //crates/e2e:snapshot-stack)"]
async fn snapshot_mode_stages_a_csi_volumesnapshot_and_cleans_up() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    // The CSI hostpath StorageClass MUST be present (installed by the snapshot-stack
    // harness step). Fail loudly with the fix if it isn't — this is a required test, not
    // a skip, so a broken harness can't masquerade as a pass.
    let scs: Api<StorageClass> = Api::all(client.clone());
    assert!(
        scs.get_opt(CSI_STORAGE_CLASS)
            .await
            .expect("list storageclasses")
            .is_some(),
        "storageclass {CSI_STORAGE_CLASS} not found — run `mise run //crates/e2e:snapshot-stack` \
         (or set KOPIUR_E2E_SKIP_SNAPSHOT_STACK=1 only for shards excluding copy_methods.rs)"
    );

    ensure_repo(&client, "copymethod-csi").await;
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // A CSI-provisioned source PVC, populated + bound by a one-shot pod.
    let src = "e2e-cm-csi-src";
    pvcs.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": { "name": src, "namespace": E2E_NAMESPACE },
            "spec": {
                "accessModes": ["ReadWriteOnce"],
                "storageClassName": CSI_STORAGE_CLASS,
                "resources": { "requests": { "storage": "64Mi" } },
            },
        })),
    )
    .await
    .expect("create CSI source PVC");
    pods.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": "e2e-cm-csi-seed", "namespace": E2E_NAMESPACE },
            "spec": {
                "restartPolicy": "Never",
                "containers": [{
                    "name": "seed", "image": kopiur_e2e::consts::BUSYBOX_IMAGE,
                    "imagePullPolicy": "IfNotPresent",
                    "command": ["sh", "-c", "echo kopiur-csi > /data/marker.txt"],
                    "volumeMounts": [{ "name": "d", "mountPath": "/data" }],
                }],
                "volumes": [{ "name": "d", "persistentVolumeClaim": { "claimName": src } }],
            },
        })),
    )
    .await
    .expect("create seed pod");
    // Wait for the PVC to bind (the seed pod completing implies it bound).
    wait_until(
        "CSI source PVC Bound",
        default_timeout(),
        poll_interval(),
        || async {
            let bound = pvcs
                .get_opt(src)
                .await?
                .and_then(|p| p.status.and_then(|s| s.phase))
                .as_deref()
                == Some("Bound");
            Ok(bound.then_some(()))
        },
    )
    .await
    .expect("source PVC should bind");

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                "e2e-cm-csi-repo",
                "copymethod-csi",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Repository");
    // copyMethod: Snapshot, volumeSnapshotClassName unset → auto-select the default
    // class for the hostpath driver (annotated default by the snapshot-stack task).
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-cm-csi-policy",
                "Repository",
                "e2e-cm-csi-repo",
                serde_json::json!({
                    "copyMethod": "Snapshot",
                    "sources": [ { "pvc": { "name": src } } ],
                }),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-cm-csi-backup",
                "e2e-cm-csi-policy",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot");

    // The backup succeeds reading the staged PVC.
    wait_phase(&backups, "e2e-cm-csi-backup", "Succeeded")
        .await
        .expect("Snapshot of the CSI-staged source should Succeed");

    // status.staged recorded the VolumeSnapshot + staged PVC.
    let status = status_json(&backups, "e2e-cm-csi-backup").await;
    let staged = status.get("staged").cloned().unwrap_or_default();
    assert_eq!(
        staged.get("copyMethod").and_then(|v| v.as_str()),
        Some("Snapshot"),
        "status.staged should record copyMethod Snapshot: {status}"
    );
    assert!(
        staged
            .get("volumeSnapshotName")
            .and_then(|v| v.as_str())
            .is_some(),
        "status.staged should name the VolumeSnapshot: {status}"
    );

    // The staged PVC is reaped after success (no orphan). The controller names it
    // deterministically `<snapshot>-src`.
    let staged_pvc = "e2e-cm-csi-backup-src";
    wait_until(
        "staged PVC reaped",
        default_timeout(),
        poll_interval(),
        || async { Ok(pvcs.get_opt(staged_pvc).await?.is_none().then_some(())) },
    )
    .await
    .expect("staged PVC should be cleaned up after the backup succeeds");

    // #103 regression: the mover Job must reach a terminal `Complete` state — it must NOT
    // linger `Active` with an unschedulable replacement pod referencing the now-reaped
    // `-src` PVC (which would trip `KubeJobNotCompleted`). Before the fix, reaping the
    // staged PVC while the Job was still Active made the Job controller spawn a
    // replacement that could never schedule, pinning the Job `Active 0/1` forever.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "mover Job Complete with no stuck Active pod",
        default_timeout(),
        poll_interval(),
        || async {
            match jobs.get_opt("e2e-cm-csi-backup").await? {
                // Already TTL-reaped is also acceptable: it only self-GCs once terminal.
                None => Ok(Some(())),
                Some(job) => {
                    let status = job.status.unwrap_or_default();
                    let active = status.active.unwrap_or(0);
                    let complete = status
                        .conditions
                        .into_iter()
                        .flatten()
                        .any(|c| c.type_ == "Complete" && c.status == "True");
                    Ok((active == 0 && complete).then_some(()))
                }
            }
        },
    )
    .await
    .expect("mover Job should reach Complete with no stuck Active replacement pod (#103)");

    // Cleanup.
    let _ = backups
        .delete("e2e-cm-csi-backup", &DeleteParams::default())
        .await;
    let _ = policies
        .delete("e2e-cm-csi-policy", &DeleteParams::default())
        .await;
    let _ = repos
        .delete("e2e-cm-csi-repo", &DeleteParams::default())
        .await;
    let _ = pods
        .delete("e2e-cm-csi-seed", &DeleteParams::default())
        .await;
    let _ = pvcs.delete(src, &DeleteParams::default()).await;
}

/// EXPLICIT CLASS: `volumeSnapshotClassName` set by name lands verbatim on the
/// `VolumeSnapshot`, and a BLANK value means "unset" (auto-select) rather than "a class
/// named `` that does not exist".
///
/// The sibling test above only covers the field *unset*, so it cannot prove an explicitly
/// named class is honored — it would pass identically if the name were dropped on the floor.
///
/// The blank case is the #332-adjacent regression: Flux/Kustomize post-build substitution
/// renders `volumeSnapshotClassName: ${KOPIUR_SNAPSHOTCLASS}` as an empty value whenever the
/// variable is undefined, which used to fail the Snapshot with
/// ``volumeSnapshotClassName `` does not exist``.
#[tokio::test]
#[ignore = "requires the e2e harness + the CSI snapshot stack (mise run //crates/e2e:snapshot-stack)"]
async fn explicit_volume_snapshot_class_is_honored_and_blank_means_unset() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    // Hard requirement, same as the sibling test: a missing harness must fail loudly
    // rather than masquerade as a pass.
    let scs: Api<StorageClass> = Api::all(client.clone());
    assert!(
        scs.get_opt(CSI_STORAGE_CLASS)
            .await
            .expect("list storageclasses")
            .is_some(),
        "storageclass {CSI_STORAGE_CLASS} not found — run `mise run //crates/e2e:snapshot-stack` \
         (or set KOPIUR_E2E_SKIP_SNAPSHOT_STACK=1 only for shards excluding copy_methods.rs)"
    );

    ensure_repo(&client, "copymethod-explicit").await;
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let vs_api = volume_snapshots(&client);

    let src = "e2e-cm-explicit-src";
    pvcs.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": { "name": src, "namespace": E2E_NAMESPACE },
            "spec": {
                "accessModes": ["ReadWriteOnce"],
                "storageClassName": CSI_STORAGE_CLASS,
                "resources": { "requests": { "storage": "64Mi" } },
            },
        })),
    )
    .await
    .expect("create CSI source PVC");
    pods.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": "e2e-cm-explicit-seed", "namespace": E2E_NAMESPACE },
            "spec": {
                "restartPolicy": "Never",
                "containers": [{
                    "name": "seed", "image": kopiur_e2e::consts::BUSYBOX_IMAGE,
                    "imagePullPolicy": "IfNotPresent",
                    "command": ["sh", "-c", "echo kopiur-explicit > /data/marker.txt"],
                    "volumeMounts": [{ "name": "d", "mountPath": "/data" }],
                }],
                "volumes": [{ "name": "d", "persistentVolumeClaim": { "claimName": src } }],
            },
        })),
    )
    .await
    .expect("create seed pod");
    wait_until(
        "CSI source PVC Bound",
        default_timeout(),
        poll_interval(),
        || async {
            let bound = pvcs
                .get_opt(src)
                .await?
                .and_then(|p| p.status.and_then(|s| s.phase))
                .as_deref()
                == Some("Bound");
            Ok(bound.then_some(()))
        },
    )
    .await
    .expect("source PVC should bind");

    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                "e2e-cm-explicit-repo",
                "copymethod-explicit",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Repository");

    // --- Case 1: an explicitly named class must reach the VolumeSnapshot verbatim. ---
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-cm-explicit-policy",
                "Repository",
                "e2e-cm-explicit-repo",
                serde_json::json!({
                    "copyMethod": "Snapshot",
                    "volumeSnapshotClassName": CSI_SNAPSHOT_CLASS,
                    "sources": [ { "pvc": { "name": src } } ],
                }),
            )),
        )
        .await
        .expect("create SnapshotPolicy with an explicit class");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-cm-explicit-backup",
                "e2e-cm-explicit-policy",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot");

    // Read the class off the live VolumeSnapshot. Staging happens before the mover Job, and
    // the staged objects are reaped once the Snapshot succeeds — so capture it in the same
    // poll that discovers the name, rather than racing the reaper with a second lookup.
    let observed_class = wait_until(
        "VolumeSnapshot created with the explicit class",
        default_timeout(),
        poll_interval(),
        || async {
            let Some(name) = status_json(&backups, "e2e-cm-explicit-backup")
                .await
                .get("staged")
                .and_then(|s| s.get("volumeSnapshotName"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                return Ok(None);
            };
            Ok(vs_api.get_opt(&name).await?.and_then(|vs| {
                vs.data
                    .get("spec")
                    .and_then(|s| s.get("volumeSnapshotClassName"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            }))
        },
    )
    .await
    .expect("the VolumeSnapshot should exist and carry a class");
    assert_eq!(
        observed_class, CSI_SNAPSHOT_CLASS,
        "spec.volumeSnapshotClassName must land on the VolumeSnapshot verbatim"
    );

    wait_phase(&backups, "e2e-cm-explicit-backup", "Succeeded")
        .await
        .expect("Snapshot with an explicit VolumeSnapshotClass should Succeed");

    // --- Case 2: a BLANK class means unset — auto-select, not ExplicitNotFound(""). ---
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-cm-blank-policy",
                "Repository",
                "e2e-cm-explicit-repo",
                serde_json::json!({
                    "copyMethod": "Snapshot",
                    "volumeSnapshotClassName": "",
                    "sources": [ { "pvc": { "name": src } } ],
                }),
            )),
        )
        .await
        .expect("create SnapshotPolicy with a blank class");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-cm-blank-backup",
                "e2e-cm-blank-policy",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot");

    wait_phase(&backups, "e2e-cm-blank-backup", "Succeeded")
        .await
        .expect(
            "a blank volumeSnapshotClassName must auto-select the default class, not fail with \
             NoVolumeSnapshotClass",
        );
    let blank_status = status_json(&backups, "e2e-cm-blank-backup").await;
    let staged_reason = blank_status
        .get("conditions")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
        .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("SourceStaged"))
        .and_then(|c| c.get("reason"))
        .and_then(|r| r.as_str())
        .unwrap_or_default()
        .to_string();
    assert_ne!(
        staged_reason, "NoVolumeSnapshotClass",
        "a blank class must never be reported as a missing explicit class: {blank_status}"
    );

    // Cleanup.
    for name in ["e2e-cm-explicit-backup", "e2e-cm-blank-backup"] {
        let _ = backups.delete(name, &DeleteParams::default()).await;
    }
    for name in ["e2e-cm-explicit-policy", "e2e-cm-blank-policy"] {
        let _ = policies.delete(name, &DeleteParams::default()).await;
    }
    let _ = repos
        .delete("e2e-cm-explicit-repo", &DeleteParams::default())
        .await;
    let _ = pods
        .delete("e2e-cm-explicit-seed", &DeleteParams::default())
        .await;
    let _ = pvcs.delete(src, &DeleteParams::default()).await;
}

/// DETACH BEFORE DELETE (#784): the staged claim is deleted only once no
/// `VolumeAttachment` names its PV.
///
/// The CSI provisioner refuses to delete a volume that a `VolumeAttachment` still
/// names, and logs a `VolumeFailedDelete` Warning on the PV for every attempt. The
/// operator used to delete the staged claim the moment the mover pod was gone, while
/// the detach was still running, so every staged backup left those warnings behind.
///
/// A real detach finishes in a second or two, which no test can observe reliably. So
/// this plants a `VolumeAttachment` that names the staged PV with an attacher nobody
/// serves: it stays until the test deletes it. While it exists the claim must stay,
/// undeleted and stamped with the start of the wait, and the `VolumeSnapshot` behind
/// it must stay too. Once it is gone the claim goes.
///
/// Before the fix the claim was deleted as soon as the backup succeeded, so the first
/// wait below fails on it.
#[tokio::test]
#[ignore = "requires the e2e harness + the CSI snapshot stack (mise run //crates/e2e:snapshot-stack)"]
async fn a_staged_claim_is_kept_until_its_volume_is_detached() {
    use k8s_openapi::api::storage::v1::VolumeAttachment;
    use std::time::Duration;

    /// The operator's mark on a claim whose deletion waits for the detach
    /// (`DETACH_WAIT_STARTED_ANNOTATION` in the controller).
    const DETACH_WAIT_STARTED: &str = "kopiur.home-operations.com/detach-wait-started";
    const PLANTED: &str = "e2e-cm-detach-planted";

    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    let scs: Api<StorageClass> = Api::all(client.clone());
    assert!(
        scs.get_opt(CSI_STORAGE_CLASS)
            .await
            .expect("list storageclasses")
            .is_some(),
        "storageclass {CSI_STORAGE_CLASS} not found — run `mise run //crates/e2e:snapshot-stack` \
         (or set KOPIUR_E2E_SKIP_SNAPSHOT_STACK=1 only for shards excluding copy_methods.rs)"
    );

    ensure_repo(&client, "copymethod-detach").await;
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let attachments: Api<VolumeAttachment> = Api::all(client.clone());
    // A leftover from an aborted run would hold this run's wait for nothing.
    let _ = attachments.delete(PLANTED, &DeleteParams::default()).await;

    let src = "e2e-cm-detach-src";
    pvcs.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": { "name": src, "namespace": E2E_NAMESPACE },
            "spec": {
                "accessModes": ["ReadWriteOnce"],
                "storageClassName": CSI_STORAGE_CLASS,
                "resources": { "requests": { "storage": "64Mi" } },
            },
        })),
    )
    .await
    .expect("create CSI source PVC");
    pods.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": "e2e-cm-detach-seed", "namespace": E2E_NAMESPACE },
            "spec": {
                "restartPolicy": "Never",
                "containers": [{
                    "name": "seed", "image": kopiur_e2e::consts::BUSYBOX_IMAGE,
                    "imagePullPolicy": "IfNotPresent",
                    "command": ["sh", "-c", "echo kopiur-detach > /data/marker.txt"],
                    "volumeMounts": [{ "name": "d", "mountPath": "/data" }],
                }],
                "volumes": [{ "name": "d", "persistentVolumeClaim": { "claimName": src } }],
            },
        })),
    )
    .await
    .expect("create seed pod");
    wait_until(
        "CSI source PVC Bound",
        default_timeout(),
        poll_interval(),
        || async {
            let bound = pvcs
                .get_opt(src)
                .await?
                .and_then(|p| p.status.and_then(|s| s.phase))
                .as_deref()
                == Some("Bound");
            Ok(bound.then_some(()))
        },
    )
    .await
    .expect("source PVC should bind");

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                "e2e-cm-detach-repo",
                "copymethod-detach",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Repository");
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-cm-detach-policy",
                "Repository",
                "e2e-cm-detach-repo",
                serde_json::json!({
                    "copyMethod": "Snapshot",
                    "sources": [ { "pvc": { "name": src } } ],
                }),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-cm-detach-backup",
                "e2e-cm-detach-policy",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot");

    // The staged claim binds before the mover Job is created, so the PV is known
    // while the mover has yet to start. Poll fast: the attachment must be in place
    // before the backup finishes and the cleanup looks for one.
    let staged_pvc = "e2e-cm-detach-backup-src";
    let staged_pv = wait_until(
        "staged PVC bound to a PV",
        default_timeout(),
        Duration::from_millis(250),
        || async {
            Ok(pvcs
                .get_opt(staged_pvc)
                .await?
                .and_then(|p| p.spec.and_then(|s| s.volume_name))
                .filter(|v| !v.is_empty()))
        },
    )
    .await
    .expect("the staged PVC should bind");
    attachments
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "storage.k8s.io/v1", "kind": "VolumeAttachment",
                "metadata": { "name": PLANTED },
                "spec": {
                    // No external-attacher watches this name, so nothing ever
                    // removes the object but this test.
                    "attacher": "nobody.e2e.kopiur.invalid",
                    "nodeName": "e2e-no-such-node",
                    "source": { "persistentVolumeName": staged_pv },
                },
            })),
        )
        .await
        .expect("plant a VolumeAttachment naming the staged PV");

    wait_phase(&backups, "e2e-cm-detach-backup", "Succeeded")
        .await
        .expect("Snapshot of the CSI-staged source should Succeed");

    // The cleanup finds the attachment and waits. A claim that is deleted here (the
    // behaviour before the fix) ends the wait at once, as a failure.
    let waiting = wait_until(
        "staged PVC marked as waiting for the detach",
        default_timeout(),
        Duration::from_secs(1),
        || async {
            let Some(pvc) = pvcs.get_opt(staged_pvc).await? else {
                return Ok(Some(Err("the staged PVC is gone".to_string())));
            };
            if pvc.metadata.deletion_timestamp.is_some() {
                return Ok(Some(Err("the staged PVC is being deleted".to_string())));
            }
            let stamped = pvc
                .metadata
                .annotations
                .is_some_and(|a| a.contains_key(DETACH_WAIT_STARTED));
            Ok(stamped.then_some(Ok(())))
        },
    )
    .await
    .expect("the cleanup should reach the staged PVC");
    if let Err(why) = waiting {
        panic!("{why} while a VolumeAttachment still names its PV `{staged_pv}` (#784)");
    }

    // It keeps waiting across several cleanup passes (the operator looks again every
    // 5s), and nothing behind the claim runs ahead of it: the VolumeSnapshot stays.
    let vs_name = status_json(&backups, "e2e-cm-detach-backup")
        .await
        .pointer("/staged/volumeSnapshotName")
        .and_then(|v| v.as_str())
        .expect("status.staged names the VolumeSnapshot")
        .to_string();
    for _ in 0..15 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let pvc = pvcs
            .get_opt(staged_pvc)
            .await
            .expect("get staged PVC")
            .expect("the staged PVC stays while its volume is attached");
        assert!(
            pvc.metadata.deletion_timestamp.is_none(),
            "the staged PVC must not be deleted while its volume is attached"
        );
    }
    assert!(
        volume_snapshots(&client)
            .get_opt(&vs_name)
            .await
            .expect("get VolumeSnapshot")
            .is_some(),
        "the VolumeSnapshot `{vs_name}` must outlive the staged PVC"
    );

    // The detach finishes: the claim, and then the VolumeSnapshot, go.
    attachments
        .delete(PLANTED, &DeleteParams::default())
        .await
        .expect("delete the planted VolumeAttachment");
    wait_until(
        "staged PVC reaped after the detach",
        default_timeout(),
        poll_interval(),
        || async { Ok(pvcs.get_opt(staged_pvc).await?.is_none().then_some(())) },
    )
    .await
    .expect("the staged PVC should be deleted once nothing names its PV");
    wait_until(
        "VolumeSnapshot reaped after the detach",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(volume_snapshots(&client)
                .get_opt(&vs_name)
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the VolumeSnapshot should be deleted after the staged PVC");

    // Cleanup.
    let _ = attachments.delete(PLANTED, &DeleteParams::default()).await;
    let _ = backups
        .delete("e2e-cm-detach-backup", &DeleteParams::default())
        .await;
    let _ = policies
        .delete("e2e-cm-detach-policy", &DeleteParams::default())
        .await;
    let _ = repos
        .delete("e2e-cm-detach-repo", &DeleteParams::default())
        .await;
    let _ = pods
        .delete("e2e-cm-detach-seed", &DeleteParams::default())
        .await;
    let _ = pvcs.delete(src, &DeleteParams::default()).await;
}
