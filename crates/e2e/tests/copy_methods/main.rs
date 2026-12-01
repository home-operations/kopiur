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

use common::*;
use kopiur_e2e::common;

use kube::Api;
use kube::api::{DeleteParams, PostParams};
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use k8s_openapi::api::storage::v1::StorageClass;
use kopiur_api::{Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod snapshot_class;
mod snapshot_mode;
mod staged_claim_detach;

/// The storage class + snapshot class the `snapshot-stack` mise task installs.
const CSI_STORAGE_CLASS: &str = "csi-hostpath-sc";

fn volume_snapshots(client: &kube::Client) -> Api<DynamicObject> {
    let ar = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("snapshot.storage.k8s.io", "v1", "VolumeSnapshot"),
        "volumesnapshots",
    );
    Api::namespaced_with(client.clone(), E2E_NAMESPACE, &ar)
}
