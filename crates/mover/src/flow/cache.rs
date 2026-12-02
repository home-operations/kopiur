//! Where this mover's kopia caches live, and the scrub of what older movers
//! left at the root of a sized cache volume.

use std::path::PathBuf;

use tracing::info;

/// The directory that holds this mover's kopia caches: the parent of the
/// `KOPIA_CACHE_DIRECTORY` the controller stamped on the Job. That is the
/// sized cache volume ([`kopiur_kopia::env::CACHE_VOLUME_DIR`]) when the run
/// has one, and the pod-local `emptyDir` otherwise. Every extra kopia cache a
/// flow opens (a seed or replication source, say) goes beside the main one, so
/// the budgets that were sized for that volume hold.
pub(crate) fn cache_root() -> PathBuf {
    cache_root_of(std::env::var(kopiur_kopia::env::CACHE_DIRECTORY_ENV).ok())
}

/// [`cache_root`] for a given `KOPIA_CACHE_DIRECTORY`. Pure.
pub(crate) fn cache_root_of(cache_directory: Option<String>) -> PathBuf {
    cache_directory
        .map(PathBuf::from)
        .and_then(|dir| dir.parent().map(PathBuf::from))
        .filter(|root| root.is_absolute() && root != std::path::Path::new("/"))
        .unwrap_or_else(|| PathBuf::from(kopiur_kopia::env::DEFAULT_CACHE_DIR))
}

/// Remove what older movers left at the root of a sized cache volume, where
/// they kept everything: kopia's config files (with the backend credentials
/// in plain text), the staged credential files, and the logs. Only the cache
/// directories belong there now, and a persistent cache PVC outlives every
/// pod, so those files would stay on it for good.
///
/// Every regular file at the root is one of those (the caches are
/// directories), plus the `creds` and `logs` directories. Best effort: a file
/// that cannot be removed is logged, never fatal.
///
/// Only the mount the controller dedicates to a sized cache volume
/// ([`kopiur_kopia::env::CACHE_VOLUME_DIR`]) is ever scrubbed. A mover started
/// by hand with its own `KOPIA_CACHE_DIRECTORY` keeps its cache in a directory
/// that may hold anything.
pub(crate) fn scrub_legacy_cache_volume(root: &std::path::Path) {
    if root != std::path::Path::new(kopiur_kopia::env::CACHE_VOLUME_DIR) {
        return;
    }
    scrub_cache_volume_root(root);
}

/// [`scrub_legacy_cache_volume`] without the mount check, so it can be tested
/// on a temporary directory.
pub(crate) fn scrub_cache_volume_root(root: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let removed = if kind.is_dir() {
            match entry.file_name().to_str() {
                Some("creds" | "logs") => std::fs::remove_dir_all(&path),
                Some(_) | None => continue,
            }
        } else {
            std::fs::remove_file(&path)
        };
        match removed {
            Ok(()) => {
                info!(path = %path.display(), "removed a file an older mover left on the cache volume")
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "could not remove a file an older mover left on the cache volume");
            }
        }
    }
}
