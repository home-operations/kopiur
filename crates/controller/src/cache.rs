//! Mover kopia-cache resolution: combine a repository's `cacheDefaults` with a
//! run's `mover.cache`, and project the result onto the two consumers — the
//! connect-time cache budgets ([`kopiur_kopia::CacheTuning`]) and (in the Job
//! builder) the cache volume. One place so backup/restore/maintenance resolve the
//! cache identically (ADR §3.1).

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kopiur_api::common::{
    CacheDefaults, CacheVolumeMode, LegacyBudgets, ResolvedCache, ScratchDefaults,
};
use kopiur_api::snapshot_policy::DeepVerification;
use kopiur_kopia::CacheTuning;

use crate::error::Result;
use crate::io::{CachePvcOwner, ResolvedRepository};
use crate::jobs::CacheVolume;

/// The mover's **effective** cache config: the repository's `moverDefaults.cache`
/// (inherited base) overlaid field-by-field by the run's `mover.cache` (override).
/// `None` when neither sets anything. Equivalent to `resolve_mover(...).cache`
/// (ADR-0004 §1) — kept as the single cache resolver for backup/restore/maintenance.
pub fn effective_cache(
    repo: &ResolvedRepository,
    mover_cache: Option<&CacheDefaults>,
) -> Option<CacheDefaults> {
    CacheDefaults::merge(
        repo.mover_defaults.as_ref().and_then(|m| m.cache.as_ref()),
        mover_cache,
    )
}

/// The deep-verify **scratch** volume's **effective** config: the repository's
/// `moverDefaults.scratch` (inherited base) overlaid field-by-field by the recipe's
/// `verification.deep.{storageClassName,capacity}` (override). `None` when neither
/// sets anything. The scratch sibling of [`effective_cache`] — pure and synchronous
/// (scratch is always ephemeral, so there is never a persistent PVC to provision).
pub fn effective_scratch(
    repo: &ResolvedRepository,
    deep: &DeepVerification,
) -> Option<ScratchDefaults> {
    // Only treat the recipe as an override when it actually sets a field, so a bare
    // `verification.deep` (schedule only) leaves the repo default untouched and
    // "nothing anywhere" collapses to `None`.
    let recipe =
        (deep.storage_class_name.is_some() || deep.capacity.is_some()).then(|| ScratchDefaults {
            storage_class_name: deep.storage_class_name.clone(),
            capacity: deep.capacity.clone(),
        });
    ScratchDefaults::merge(
        repo.mover_defaults
            .as_ref()
            .and_then(|m| m.scratch.as_ref()),
        recipe.as_ref(),
    )
}

/// The kopia cache budgets (`--content/metadata-cache-size-mb`) for an effective
/// cache config, resolved against `capacity` — the size of the cache volume the
/// mover actually mounts (`None` for an `emptyDir`; see [`ResolvedCacheVolume`]).
///
/// Thin wrapper over [`kopiur_api::common::resolve_cache_budgets`], the one place the
/// math lives (#613): percent/size/MiB budgets, the capacity defaults (content 60%,
/// metadata 15%), and the 90%-of-capacity bound. Legacy `*CacheSizeMb` values pass
/// through unchanged so an object admitted before the bound keeps running. An
/// unresolvable merged config (e.g. a `{ percent }` with no capacity on any layer)
/// is a typed `Validation` error naming the field and the fix.
pub fn cache_budgets(
    effective: Option<&CacheDefaults>,
    capacity: Option<&str>,
) -> Result<ResolvedCache> {
    let Some(c) = effective else {
        return Ok(ResolvedCache::default());
    };
    kopiur_api::common::resolve_cache_budgets(
        c,
        capacity,
        LegacyBudgets::PassThrough,
        "mover.cache",
    )
    .map_err(|e| {
        crate::error::Error::Validation(format!(
            "the effective mover cache (moverDefaults.cache merged with mover.cache) cannot be \
             resolved: {e}"
        ))
    })
}

/// [`cache_budgets`] projected onto the mover's connect-time [`CacheTuning`].
pub fn cache_tuning(
    effective: Option<&CacheDefaults>,
    capacity: Option<&str>,
) -> Result<CacheTuning> {
    cache_budgets(effective, capacity).map(|r| tuning_of(&r))
}

/// The connect-time flags for resolved budgets.
pub fn tuning_of(r: &ResolvedCache) -> CacheTuning {
    CacheTuning {
        content_cache_size_mb: r.content_cache_size_mb,
        metadata_cache_size_mb: r.metadata_cache_size_mb,
    }
}

/// The capacity cache budgets resolve against for a per-run volume decided purely
/// from config: a sized ephemeral volume's `capacity`, nothing for an `emptyDir`.
/// (A persistent PVC's capacity comes from [`resolve_cache_volume`], which reads
/// the live claim.)
pub fn configured_capacity(volume: &CacheVolume) -> Option<&str> {
    match volume {
        CacheVolume::Ephemeral { capacity, .. } => Some(capacity),
        CacheVolume::EmptyDir | CacheVolume::Pvc { .. } => None,
    }
}

/// A resolved cache volume plus the capacity kopia's budgets must fit in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCacheVolume {
    /// The volume the mover mounts.
    pub volume: CacheVolume,
    /// The capacity budgets resolve against: `None` for an `emptyDir`, the sized
    /// ephemeral volume's `capacity`, or a persistent claim's EFFECTIVE capacity
    /// (see [`crate::io::EnsuredCachePvc::capacity`]).
    pub capacity: Option<String>,
    /// The capacity the config asks for — what admission validated the budgets
    /// against. Equal to `capacity` for per-run volumes; a persistent claim can be
    /// smaller while a resize is pending or after a refused expansion.
    pub configured: Option<String>,
}

impl ResolvedCacheVolume {
    fn per_run(volume: CacheVolume) -> Self {
        let capacity = configured_capacity(&volume).map(str::to_string);
        Self {
            volume,
            configured: capacity.clone(),
            capacity,
        }
    }
}

/// The persistent claim `volume` mounts in `namespace` (the mover's), for
/// `status.resolved.cache.claim`; `None` for a per-run volume. Exhaustive (no
/// `_ =>`): a new volume shape must decide whether it is a claim someone can
/// look up.
pub fn mounted_claim(
    volume: &CacheVolume,
    namespace: &str,
) -> Option<kopiur_api::common::CacheClaimRef> {
    match volume {
        CacheVolume::Pvc { claim_name } => Some(kopiur_api::common::CacheClaimRef {
            namespace: namespace.to_string(),
            name: claim_name.clone(),
        }),
        CacheVolume::EmptyDir | CacheVolume::Ephemeral { .. } => None,
    }
}

/// The budgets for a resolved cache volume (#707 review): resolved against the
/// CONFIGURED capacity — the one admission validated, so an admitted edit can
/// never fail here just because the claim has not grown yet — then scaled down
/// to the capacity actually mounted ([`kopiur_api::common::fit_cache_budgets`]).
/// Failing here instead would block the very mover pod whose mount finishes a
/// `FileSystemResizePending` expansion, forever.
pub fn cache_budgets_for_volume(
    effective: Option<&CacheDefaults>,
    volume: &ResolvedCacheVolume,
) -> Result<ResolvedCache> {
    let r = cache_budgets(effective, volume.configured.as_deref())?;
    Ok(match volume.capacity.as_deref() {
        Some(mounted) => kopiur_api::common::fit_cache_budgets(&r, mounted),
        None => r,
    })
}

/// The cache volume and kopia budgets for a replication mover (#707 review).
///
/// Like verification ([`verify_cache_volume`]), a replication run always gets a
/// per-run volume — `mode: Persistent` is coerced to a fresh ephemeral one,
/// because a replication Job must not attach a `ReadWriteOnce` cache claim that
/// another run may hold. `kopia_caches` is how many repository connections keep a
/// kopia cache on that one volume: 1 for a `RepositoryReplication` (connect the
/// source, `sync-to` the destination's blob storage), 2 for a
/// `SnapshotReplication` (source AND destination connected), so the budgets are
/// split and every cache together still fits.
pub fn replication_cache(
    effective: Option<&CacheDefaults>,
    kopia_caches: std::num::NonZeroU32,
) -> Result<(CacheVolume, CacheTuning)> {
    let ways = i64::from(kopia_caches.get());
    // Each connection needs room for 1MiB + 1MiB under the 90% ceiling (3Mi), or one
    // of its caches would run at kopia's unbounded default (#714 review). Admission
    // refuses a smaller shared capacity on a new or edited block; a STORED one is not
    // refused here (that would stop a working replication on upgrade) — its per-run
    // volume is raised to the minimum instead.
    let min_mib = 3 * ways;
    let raised;
    let effective = match effective {
        Some(c)
            if ways > 1
                && c.capacity
                    .as_deref()
                    .and_then(kopiur_api::common::quantity_to_mib)
                    .is_some_and(|mib| mib < min_mib) =>
        {
            raised = CacheDefaults {
                capacity: Some(format!("{min_mib}Mi")),
                ..c.clone()
            };
            Some(&raised)
        }
        other => other,
    };
    let volume = verify_cache_volume(effective);
    let configured = configured_capacity(&volume);
    let r = cache_budgets(effective, configured)?;
    let share_mib = configured
        .and_then(kopiur_api::common::quantity_to_mib)
        .map(|mib| mib / ways);
    let r = match share_mib {
        Some(share) if ways > 1 => kopiur_api::common::fit_cache_budgets(&r, &format!("{share}Mi")),
        _ => r,
    };
    Ok((volume, tuning_of(&r)))
}

/// Surface what [`crate::io::ensure_cache_pvc`] did about a cache PVC's size (#613)
/// as an Event on the claim's owner: `Normal` for a grow, `Warning` (what / why /
/// fix) when a capacity change could not be applied. Best-effort, never fatal.
pub async fn report_cache_pvc_resize(
    ctx: &crate::context::Context,
    ns: &str,
    owner: &CachePvcOwner,
    ensured: &crate::io::EnsuredCachePvc,
) {
    let claim = owner.claim_label(ns, &ensured.claim_name);
    let Some(ev) = cache_pvc_resize_event(&claim, &ensured.resize, &owner.recreate_hint()) else {
        return;
    };
    let regarding = owner.event_ref(ns);
    match ev.severity {
        ResizeEventSeverity::Normal => {
            crate::io::publish_normal_event_on_ref(ctx, &regarding, ev.reason, "Resize", &ev.note)
                .await;
        }
        ResizeEventSeverity::Warning => {
            crate::io::publish_warning_event_on_ref(ctx, &regarding, ev.reason, "Resize", &ev.note)
                .await;
        }
    }
}

/// The Warning for a cache claim that belongs to someone else
/// ([`crate::io::CachePvcClaim::Foreign`]). Pure, so the what/why/fix wording is
/// unit-tested.
pub fn cache_pvc_conflict_note(claim: &str) -> String {
    format!(
        "kopia cache PVC `{claim}` already exists and belongs to a different owner, so this run \
         does not mount it and starts with an empty cache volume instead. Backups continue \
         without a warm cache. Fix: delete that PVC (or the object that owns it); the next run \
         then creates the cache PVC."
    )
}

/// Ensure the persistent cache claim `claim_name` in `ns` for `owner` and resolve
/// it to the volume the mover mounts. A claim of that name that belongs to
/// someone else is never mounted: the run gets a fresh sized volume instead, and
/// a Warning on the owner says why. So does a run whose owner can no longer
/// delete a claim ([`crate::io::CachePvcClaim::Orphaned`]). A cache is an
/// optimization, so it must not stop a backup.
async fn persistent_cache_volume(
    ctx: &crate::context::Context,
    ns: &str,
    owner: &CachePvcOwner,
    claim_name: &str,
    capacity: &str,
    storage_class: Option<&str>,
) -> Result<ResolvedCacheVolume> {
    use crate::io::CachePvcClaim;
    let per_run = || {
        ResolvedCacheVolume::per_run(CacheVolume::Ephemeral {
            capacity: capacity.to_string(),
            storage_class: storage_class.map(str::to_string),
        })
    };
    match crate::io::ensure_cache_pvc(&ctx.client, ns, claim_name, owner, capacity, storage_class)
        .await?
    {
        CachePvcClaim::Ensured(ensured) => {
            if ensured.created {
                // The only place a central claim's name and namespace reach
                // its owner's author, who cannot list the operator namespace.
                crate::io::publish_normal_event_on_ref(
                    ctx,
                    &owner.event_ref(ns),
                    "CachePvcCreated",
                    "Provision",
                    &format!(
                        "Created kopia cache PVC `{}` ({capacity}). Later runs start with the \
                         cache this run leaves there.",
                        owner.claim_label(ns, &ensured.claim_name)
                    ),
                )
                .await;
            }
            report_cache_pvc_resize(ctx, ns, owner, &ensured).await;
            Ok(ResolvedCacheVolume {
                volume: CacheVolume::Pvc {
                    claim_name: ensured.claim_name,
                },
                capacity: Some(ensured.capacity),
                configured: Some(capacity.to_string()),
            })
        }
        CachePvcClaim::Foreign => {
            crate::io::publish_warning_event_on_ref(
                ctx,
                &owner.event_ref(ns),
                "CachePvcNameConflict",
                "Provision",
                &cache_pvc_conflict_note(&owner.claim_label(ns, claim_name)),
            )
            .await;
            Ok(per_run())
        }
        // The claim is on its way out (with its owner, or for a cache reset):
        // nothing to report.
        CachePvcClaim::Terminating | CachePvcClaim::Orphaned => Ok(per_run()),
    }
}

/// Event severity for a cache-PVC resize outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEventSeverity {
    /// The resize happened.
    Normal,
    /// A capacity change could not be applied.
    Warning,
}

/// The Event a cache-PVC resize outcome produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeEvent {
    /// `Normal` or `Warning`.
    pub severity: ResizeEventSeverity,
    /// Machine-readable reason.
    pub reason: &'static str,
    /// What happened, why, and the fix.
    pub note: String,
}

/// The Event for a cache-PVC resize outcome; `None` when nothing changed.
/// `recreate` is how this claim's owner gets it re-created
/// ([`CachePvcOwner::recreate_hint`]). Pure, so the what/why/fix wording is
/// unit-tested.
pub fn cache_pvc_resize_event(
    claim: &str,
    resize: &crate::io::CachePvcResize,
    recreate: &str,
) -> Option<ResizeEvent> {
    use crate::io::CachePvcResize;
    // Exhaustive (no `_ =>`): a new outcome must decide whether it is surfaced.
    match resize {
        CachePvcResize::Unchanged => None,
        CachePvcResize::Expanded { from, to } => Some(ResizeEvent {
            severity: ResizeEventSeverity::Normal,
            reason: "CachePvcExpanded",
            note: format!(
                "Grew kopia cache PVC `{claim}` from {from} to {to} to match mover.cache.capacity. \
                 The volume resizes in the background; cache budgets use the smaller size until \
                 it has."
            ),
        }),
        CachePvcResize::ExpansionNotAllowed {
            current,
            requested,
            reason,
        } => Some(ResizeEvent {
            severity: ResizeEventSeverity::Warning,
            reason: "CachePvcExpansionNotAllowed",
            note: format!(
                "kopia cache PVC `{claim}` is {current} but mover.cache.capacity asks for \
                 {requested}; it was not grown because {reason}. Backups continue with cache \
                 budgets sized to {current}. Fix: use a StorageClass with \
                 `allowVolumeExpansion: true`, or {recreate} at \
                 {requested} (the cache is rebuilt; no backup data is lost)."
            ),
        }),
        CachePvcResize::ShrinkRefused { current, requested } => Some(ResizeEvent {
            severity: ResizeEventSeverity::Warning,
            reason: "CachePvcShrinkRefused",
            note: format!(
                "mover.cache.capacity {requested} is smaller than kopia cache PVC `{claim}` \
                 ({current}), and Kubernetes cannot shrink a PVC, so it keeps {current}. Cache \
                 budgets follow the smaller {requested}. Fix: {recreate} at {requested} (the \
                 cache is rebuilt; no backup data is lost), or \
                 set capacity back to {current}."
            ),
        }),
    }
}

/// Resolve how the mover's kopia cache **volume** is provisioned from an effective
/// cache config (ADR §3.1):
/// - no config, or no `capacity` → an `emptyDir` ([`CacheVolume::EmptyDir`]);
/// - `mode: Ephemeral` (default) with a `capacity` → a sized generic ephemeral
///   volume ([`CacheVolume::Ephemeral`]);
/// - `mode: Persistent` with a `capacity` → a controller-owned PVC reused across the
///   owner's runs ([`CacheVolume::Pvc`]), provisioned here (owner-referenced for GC).
///
/// `cache_owner` owns a persistent cache PVC (e.g. the `SnapshotPolicy` for backups, so
/// the warm cache survives individual `Snapshot` CRs); `claim_name` is its stable name
/// in `ns`, the namespace the mover runs in.
///
/// An existing persistent PVC is grown (never shrunk) toward `capacity`, and any
/// resize outcome is reported on `cache_owner` ([`report_cache_pvc_resize`]).
pub async fn resolve_cache_volume(
    ctx: &crate::context::Context,
    ns: &str,
    cache_owner: CachePvcOwner,
    claim_name: &str,
    effective: Option<&CacheDefaults>,
) -> Result<ResolvedCacheVolume> {
    let Some(c) = effective else {
        return Ok(ResolvedCacheVolume::per_run(CacheVolume::EmptyDir));
    };
    // A sized volume needs a capacity; without one, fall back to an emptyDir.
    let Some(capacity) = c.capacity.clone() else {
        return Ok(ResolvedCacheVolume::per_run(CacheVolume::EmptyDir));
    };
    match c.effective_mode() {
        CacheVolumeMode::Persistent => {
            persistent_cache_volume(
                ctx,
                ns,
                &cache_owner,
                claim_name,
                &capacity,
                c.storage_class_name.as_deref(),
            )
            .await
        }
        CacheVolumeMode::Ephemeral => Ok(ResolvedCacheVolume::per_run(CacheVolume::Ephemeral {
            capacity,
            storage_class: c.storage_class_name.clone(),
        })),
    }
}

/// Resolve the **verification** mover's kopia cache volume from an effective cache
/// config. Verify inherits `moverDefaults.cache` like every other mover, but — being
/// a separate, infrequent lifecycle from backups — it must **never attach the
/// `SnapshotPolicy`'s persistent (warm) cache PVC**: that PVC is `ReadWriteOnce` and
/// owned by the backup path, so sharing it would risk a Multi-Attach race and entangle
/// lifecycles. So `mode` is ignored here and the result is always per-run ephemeral:
/// - a `capacity` (under either `Ephemeral` *or* `Persistent` mode) → a fresh sized
///   generic ephemeral volume ([`CacheVolume::Ephemeral`], honoring `storageClassName`);
/// - no `capacity` → an `emptyDir`.
///
/// Pure (no IO): unlike [`resolve_cache_volume`] there is never an owned PVC to
/// provision, so this needs no client. The cache **budgets** are applied separately via
/// [`cache_tuning`] in the verify work-spec, so volume + budgets share one
/// [`effective_cache`] source.
pub fn verify_cache_volume(effective: Option<&CacheDefaults>) -> CacheVolume {
    match effective.and_then(|c| c.capacity.clone()) {
        Some(capacity) => CacheVolume::Ephemeral {
            capacity,
            storage_class: effective.and_then(|c| c.storage_class_name.clone()),
        },
        None => CacheVolume::EmptyDir,
    }
}

/// The cache volume for a run that must not use its owner's persistent cache PVC
/// (a central backup whose `SnapshotPolicy` is being deleted). Same rule as
/// [`verify_cache_volume`]: a `capacity` yields a fresh sized ephemeral volume
/// whatever the `mode`, and no `capacity` yields an `emptyDir`.
pub fn per_run_cache_volume(effective: Option<&CacheDefaults>) -> ResolvedCacheVolume {
    ResolvedCacheVolume::per_run(verify_cache_volume(effective))
}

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

#[cfg(test)]
mod tests;
