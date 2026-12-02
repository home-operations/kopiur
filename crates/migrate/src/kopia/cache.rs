//! The fork mover's cache knobs → a kopiur `mover.cache` block.

use crate::translate::Translation;

/// The fork mover's cache knobs, as read off a ReplicationSource/Destination.
pub(super) struct ForkCache<'a> {
    pub(super) capacity: Option<&'a str>,
    pub(super) storage_class: Option<&'a str>,
    pub(super) metadata_mb: Option<i64>,
    pub(super) content_mb: Option<i64>,
}

/// Translate the fork's mover cache knobs into a kopiur `mover.cache` block for
/// `kind` (`SnapshotPolicy` / `Restore`), recording every field.
///
/// The MiB budgets carry over as `metadataCacheSizeMb` / `contentCacheSizeMb` —
/// unless, against `cacheCapacity`, they would fail kopiur's admission bound (each
/// within the capacity, the pair within 90% of it; #613). VolSync accepted such
/// budgets and the cache then filled its volume; emitting them would only produce a
/// manifest the webhook refuses. They are dropped instead — marked `Unmappable`
/// (so `--strict` flags it) — and kopiur's capacity defaults apply.
pub(super) fn map_mover_cache(
    t: &mut Translation,
    kind: &str,
    fork: ForkCache<'_>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut cache = serde_json::Map::new();
    if let Some(cap) = fork.capacity {
        cache.insert("capacity".into(), serde_json::json!(cap));
        t.mapped(
            "spec.kopia.cacheCapacity",
            &format!("{kind}.spec.mover.cache.capacity"),
        );
    }
    if let Some(class) = fork.storage_class {
        cache.insert("storageClassName".into(), serde_json::json!(class));
        t.mapped(
            "spec.kopia.cacheStorageClassName",
            &format!("{kind}.spec.mover.cache.storageClassName"),
        );
    }
    let candidate = kopiur_api::common::CacheDefaults {
        capacity: fork.capacity.map(str::to_string),
        metadata_cache_size_mb: fork.metadata_mb,
        content_cache_size_mb: fork.content_mb,
        ..Default::default()
    };
    if let Some(err) = kopiur_api::validate::validate_cache_legacy_budgets(
        Some(&candidate),
        None,
        &format!("{kind}.spec.mover.cache"),
    ) {
        for field in [
            fork.metadata_mb
                .map(|_| "spec.kopia.metadataCacheSizeLimitMB"),
            fork.content_mb
                .map(|_| "spec.kopia.contentCacheSizeLimitMB"),
        ]
        .into_iter()
        .flatten()
        {
            t.unmappable(
                field,
                &format!(
                    "the fork's cache budgets do not fit cacheCapacity ({err}). kopiur refuses \
                     them, because kopia overshoots its cache budgets between sweeps and the \
                     cache then fills its volume. Dropped: kopiur defaults the budgets to 60% \
                     (content) and 15% (metadata) of the capacity. Set \
                     mover.cache.contentCacheSize/metadataCacheSize by hand to override."
                ),
            );
        }
        return cache;
    }
    if let Some(mb) = fork.metadata_mb {
        cache.insert("metadataCacheSizeMb".into(), serde_json::json!(mb));
        t.mapped(
            "spec.kopia.metadataCacheSizeLimitMB",
            &format!("{kind}.spec.mover.cache.metadataCacheSizeMb"),
        );
    }
    if let Some(mb) = fork.content_mb {
        cache.insert("contentCacheSizeMb".into(), serde_json::json!(mb));
        t.mapped(
            "spec.kopia.contentCacheSizeLimitMB",
            &format!("{kind}.spec.mover.cache.contentCacheSizeMb"),
        );
    }
    cache
}
