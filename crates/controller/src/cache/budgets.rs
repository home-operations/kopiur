//! The effective cache/scratch config (repository `cacheDefaults` overlaid by the
//! run's `mover.cache`) and the kopia connect-time cache budgets it resolves to.

use crate::error::Result;
use crate::io::ResolvedRepository;
use crate::jobs::CacheVolume;
use kopiur_api::common::{CacheDefaults, LegacyBudgets, ResolvedCache, ScratchDefaults};
use kopiur_api::snapshot_policy::DeepVerification;
use kopiur_kopia::CacheTuning;

use super::ResolvedCacheVolume;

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
/// (A persistent PVC's capacity comes from [`resolve_cache_volume`](super::resolve_cache_volume), which reads
/// the live claim.)
pub fn configured_capacity(volume: &CacheVolume) -> Option<&str> {
    match volume {
        CacheVolume::Ephemeral { capacity, .. } => Some(capacity),
        CacheVolume::EmptyDir | CacheVolume::Pvc { .. } => None,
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
