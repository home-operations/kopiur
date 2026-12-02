//! The cache volume a mover mounts: per-run (`emptyDir` / sized ephemeral) or a
//! persistent claim, resolved per consumer (backup/restore/maintenance, verify,
//! replication).

use crate::error::Result;
use crate::io::CachePvcOwner;
use crate::jobs::CacheVolume;
use kopiur_api::common::{CacheDefaults, CacheVolumeMode};
use kopiur_kopia::CacheTuning;

use super::{cache_budgets, configured_capacity, report_cache_pvc_resize, tuning_of};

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
    pub(super) fn per_run(volume: CacheVolume) -> Self {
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
pub(super) async fn persistent_cache_volume(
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
/// [`cache_tuning`](super::cache_tuning) in the verify work-spec, so volume + budgets share one
/// [`effective_cache`](super::effective_cache) source.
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
