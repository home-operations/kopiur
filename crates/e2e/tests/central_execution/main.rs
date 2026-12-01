//! e2e: `ClusterRepository.spec.execution.mode: Central`: the backup mover runs
//! in the OPERATOR namespace and reads a cross-namespace CSI snapshot restore.
//!
//! Four scenarios:
//!
//! 1. **Central backup**: a CSI PVC in a workload namespace that holds neither the
//!    repository credentials nor the repository volume is backed up by a mover Job
//!    in the operator namespace. Nothing runs in, and no Secret enters, the
//!    workload namespace; every transient object is reaped afterwards. The same
//!    scenario then restores, verifies and pins the snapshot, all from the
//!    operator namespace.
//! 2. **Refusal, then a clone**: a policy the central path cannot serve
//!    (`copyMethod: Direct`) fails with the reason, instead of quietly running a
//!    mover beside the source. A `copyMethod: Clone` policy with a
//!    `sourcePathOverride` then runs centrally: the override is what kopia
//!    records, never where the volume is mounted.
//!
//! 3. **Central group**: a `groupBy: VolumeGroupSnapshot` policy over two PVCs.
//!    One shared capture in the workload namespace, each member staged and
//!    backed up in the operator namespace.
//!
//! 4. **Persistent cache** (#760): a policy with `mover.cache.mode: Persistent`
//!    keeps ONE cache PVC in the operator namespace across its runs. The claim
//!    grows with `capacity`, never appears in the workload namespace, is named
//!    in the `Snapshot` status, and is deleted on a reset request. A central
//!    restore keeps its cache claim there too, until the `Restore` is deleted,
//!    and the claim holds the kopia cache and no credentials. Scenario 3 covers
//!    the claim for each source of a many-source policy, and its deletion with
//!    the policy.
//!
//! 5. **Cache sweep** (#760): the periodic sweep deletes a central cache PVC
//!    whose owner is gone, one that its live policy stopped using, and the PVC
//!    the policy left beside itself. It keeps the PVC that is in use.
//!
//! Needs the alpha `CrossNamespaceVolumeDataSource` feature on kube-apiserver and
//! kube-controller-manager (`crates/e2e/kind-config.yaml`) and on the CSI
//! provisioner, plus the `ReferenceGrant` CRD (`manifests/csi-snapshot`).
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

use common::*;
use kopiur_e2e::common;

use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};
use kube::{Api, Client, ResourceExt};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod, Secret};
use k8s_openapi::api::events::v1::Event;
use k8s_openapi::api::rbac::v1::RoleBinding;
use kopiur_api::{ClusterRepository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, default_timeout, ensure_namespace, poll_interval, wait_until,
};

mod cache_sweep;
mod cross_namespace_refusal;
mod group_staging;
mod operator_namespace_backup;
mod persistent_cache;

/// The workload namespace. Deliberately bare: no credentials Secret and no
/// repository PVC, so an in-namespace mover could not run here at all.
const WORKLOAD_NS: &str = "kopiur-e2e-central";
/// What the seed pod writes into the source volume.
const MARKER: &str = "kopiur-central-marker";

fn dynamic_api(
    client: &Client,
    ns: &str,
    group: &str,
    version: &str,
    kind: &str,
) -> Api<DynamicObject> {
    let plural = format!("{}s", kind.to_lowercase());
    let ar =
        ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(group, version, kind), &plural);
    Api::namespaced_with(client.clone(), ns, &ar)
}

fn volume_snapshots(client: &Client, ns: &str) -> Api<DynamicObject> {
    dynamic_api(
        client,
        ns,
        "snapshot.storage.k8s.io",
        "v1",
        "VolumeSnapshot",
    )
}

fn reference_grants(client: &Client, ns: &str) -> Api<DynamicObject> {
    dynamic_api(
        client,
        ns,
        "gateway.networking.k8s.io",
        "v1beta1",
        "ReferenceGrant",
    )
}

/// A CSI PVC in `ns` holding `/data/marker.txt`, bound.
async fn csi_source_with_marker(client: &Client, ns: &str, name: &str) {
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), ns);
    let pods: Api<Pod> = Api::namespaced(client.clone(), ns);
    let seed = format!("{name}-seed");
    // A retry of this test finds the previous attempt's objects; start clean.
    kopiur_e2e::pvc::delete_pvc_and_consumers(client, ns, name)
        .await
        .expect("clear a previous source PVC");
    pvcs.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": { "name": name, "namespace": ns },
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
            "metadata": { "name": seed, "namespace": ns },
            "spec": {
                "restartPolicy": "Never",
                "containers": [{
                    "name": "seed", "image": kopiur_e2e::consts::BUSYBOX_IMAGE,
                    "imagePullPolicy": "IfNotPresent",
                    "command": ["sh", "-c", format!("echo {MARKER} > /data/marker.txt")],
                    "volumeMounts": [{ "name": "d", "mountPath": "/data" }],
                }],
                "volumes": [{ "name": "d", "persistentVolumeClaim": { "claimName": name } }],
            },
        })),
    )
    .await
    .expect("create seed pod");
    kopiur_e2e::wait::pod_succeeded(client, ns, &seed)
        .await
        .expect("the seed pod should write the marker");
    // The seed pod is done; drop it so the workload namespace holds no pod at
    // all when the backup runs (the assertion below counts them).
    let _ = pods.delete(&seed, &DeleteParams::default()).await;
    wait_until(
        "seed pod gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(pods.get_opt(&seed).await?.is_none().then_some(())) },
    )
    .await
    .expect("the seed pod should be deleted");
}

/// A `ClusterRepository` with `execution.mode: Central` over its own repo dir.
/// Its credentials Secret and its filesystem PVC are both in the operator
/// namespace: the only place a central mover looks.
async fn central_repository(client: &Client, name: &str, subpath: &str) -> Api<ClusterRepository> {
    ensure_repo(client, subpath).await;
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let _ = crepos.delete(name, &DeleteParams::default()).await;
    wait_until(
        "previous ClusterRepository gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(crepos.get_opt(name).await?.is_none().then_some(())) },
    )
    .await
    .expect("a previous ClusterRepository must clear");
    crepos
        .create(
            &PostParams::default(),
            &cr(cluster_repository_json(
                name,
                subpath,
                serde_json::json!({ "execution": { "mode": "Central" } }),
            )),
        )
        .await
        .expect("create ClusterRepository");
    wait_phase(&crepos, name, "Ready")
        .await
        .expect("ClusterRepository should reach Ready");
    crepos
}

/// Run `backup` of `policy` in the workload namespace to `Succeeded`, and return
/// the name of its central mover Job.
async fn central_run(backups: &Api<Snapshot>, backup: &str, policy: &str) -> String {
    create_idempotent(
        backups,
        &cr(snapshot_json(
            WORKLOAD_NS,
            backup,
            policy,
            serde_json::json!({}),
        )),
        "create Snapshot",
    )
    .await;
    wait_phase(backups, backup, "Succeeded")
        .await
        .unwrap_or_else(|e| panic!("{backup} must succeed: {e}"));
    let status = status_json(backups, backup).await;
    assert_eq!(
        status["job"]["namespace"].as_str(),
        Some(E2E_NAMESPACE),
        "the run must be a central one: {status}"
    );
    status["job"]["name"]
        .as_str()
        .expect("status.job.name")
        .to_string()
}
