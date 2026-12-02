//! The cache plan for a batched snapshot-delete (`snapdel-*`) mover Job.

use crate::error::Result;
use crate::io::CachePvcOwner;
use crate::jobs::CacheVolume;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kopiur_api::common::{CacheDefaults, CacheVolumeMode};

use super::{ResolvedCacheVolume, persistent_cache_volume};

/// How a repository's `SnapshotDeleteBatch` (`snapdel-*`) Jobs get their kopia cache
/// (#582): the cache volume to mount, plus, only for a persistent claim, the PVC the
/// controller must ensure first. A typed plan rather than a bare [`CacheVolume`] so
/// the "ensure this PVC" step can never be reached without the capacity it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapdelCachePlan {
    /// Mount this per-run volume (`emptyDir` or a sized generic ephemeral volume);
    /// nothing to provision.
    Volume(CacheVolume),
    /// Ensure the repository's dedicated persistent cache PVC, then mount it.
    Persistent {
        /// The dedicated claim (see [`crate::naming::snapdel_cache_pvc_name`]).
        claim_name: String,
        /// PVC size (e.g. `10Gi`).
        capacity: String,
        /// StorageClass; `None` uses the cluster default.
        storage_class: Option<String>,
    },
}

impl SnapdelCachePlan {
    /// The volume the Job mounts under this plan.
    pub fn volume(&self) -> CacheVolume {
        match self {
            Self::Volume(v) => v.clone(),
            Self::Persistent { claim_name, .. } => CacheVolume::Pvc {
                claim_name: claim_name.clone(),
            },
        }
    }
}

/// Decide the kopia cache for a repository's batch snapshot-delete Jobs from the
/// repository's **effective** cache (`moverDefaults.cache`; a delete has no recipe
/// layer) and its effective `maxConcurrentDeleteJobs` (#582).
///
/// A delete Job connects to the repository and loads its index exactly like a
/// backup does, so an `emptyDir` cache re-downloads the whole index on every run
/// (gigabytes per Job on a large repository). The repository's cache settings are
/// therefore honored here too:
/// - no config, or no `capacity` → `emptyDir` (same as every other mover);
/// - `mode: Ephemeral` + `capacity` → a sized generic ephemeral volume, fresh each run;
/// - `mode: Persistent` + `capacity`, with at most ONE delete Job per repository at a
///   time (`maxConcurrentDeleteJobs: 1`, the default) → a dedicated warm PVC for this
///   repository's delete Jobs (`claim_name`). Never the backup's policy-owned PVC or
///   the `Maintenance` PVC: those belong to lifecycles that run concurrently with
///   deletes, and the mover keeps `repository.config` on the cache volume, so two
///   pods sharing one claim would clobber each other;
/// - `mode: Persistent` + `capacity` with `maxConcurrentDeleteJobs > 1` → coerced to
///   a sized ephemeral volume (as verification does): several delete Jobs may run at
///   once, and they cannot share one `ReadWriteOnce` claim.
///
/// Pure; [`resolve_snapdel_cache_volume`] does the IO.
pub fn snapdel_cache_plan(
    effective: Option<&CacheDefaults>,
    max_concurrent_delete_jobs: std::num::NonZeroUsize,
    claim_name: &str,
) -> SnapdelCachePlan {
    let Some(c) = effective else {
        return SnapdelCachePlan::Volume(CacheVolume::EmptyDir);
    };
    let Some(capacity) = c.capacity.clone() else {
        return SnapdelCachePlan::Volume(CacheVolume::EmptyDir);
    };
    let ephemeral = |capacity: String| {
        SnapdelCachePlan::Volume(CacheVolume::Ephemeral {
            capacity,
            storage_class: c.storage_class_name.clone(),
        })
    };
    match c.effective_mode() {
        CacheVolumeMode::Persistent if max_concurrent_delete_jobs.get() == 1 => {
            SnapdelCachePlan::Persistent {
                claim_name: claim_name.to_string(),
                capacity,
                storage_class: c.storage_class_name.clone(),
            }
        }
        CacheVolumeMode::Persistent => ephemeral(capacity),
        CacheVolumeMode::Ephemeral => ephemeral(capacity),
    }
}

/// Resolve (and, for a persistent plan, provision) the batch-delete Job's cache
/// volume. The dedicated PVC is owned by the repository CR (`owner`): a `Repository`
/// in its own namespace, or a `ClusterRepository` (a cluster-scoped owner of a
/// namespaced dependent, which Kubernetes garbage collection supports), so it is
/// deleted with the repository. Like the backup's policy-owned cache PVC, it is
/// left in place if the repository later stops using `mode: Persistent`, and is
/// garbage-collected with the repository.
pub async fn resolve_snapdel_cache_volume(
    ctx: &crate::context::Context,
    ns: &str,
    owner: OwnerReference,
    plan: &SnapdelCachePlan,
) -> Result<ResolvedCacheVolume> {
    match plan {
        SnapdelCachePlan::Volume(v) => Ok(ResolvedCacheVolume::per_run(v.clone())),
        SnapdelCachePlan::Persistent {
            claim_name,
            capacity,
            storage_class,
        } => {
            persistent_cache_volume(
                ctx,
                ns,
                &CachePvcOwner::Reference(owner),
                claim_name,
                capacity,
                storage_class.as_deref(),
            )
            .await
        }
    }
}
