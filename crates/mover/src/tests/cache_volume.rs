//! A sized cache volume holds the kopia cache only (#760): cache-root
//! resolution and the config scrub.

use super::*;

// --- #760: a sized cache volume holds the kopia cache only ---------------

/// The extra caches of a seed or replication flow go beside the main
/// cache, wherever the controller put that: the sized volume when the run
/// has one, so the budgets sized for it hold.
#[test]
fn the_cache_root_is_the_parent_of_the_stamped_cache_directory() {
    let base = kopiur_kopia::env::DEFAULT_CACHE_DIR;
    let volume = kopiur_kopia::env::CACHE_VOLUME_DIR;
    assert_eq!(
        cache_root_of(Some(format!("{volume}/cache"))),
        PathBuf::from(volume)
    );
    assert_eq!(
        cache_root_of(Some(format!("{base}/cache"))),
        PathBuf::from(base)
    );
    // Unset, relative, or at the filesystem root: the pod-local default.
    for odd in [None, Some("cache".to_string()), Some("/cache".to_string())] {
        assert_eq!(cache_root_of(odd.clone()), PathBuf::from(base), "{odd:?}");
    }
}

/// kopia writes the backend credentials in plain text into its config file,
/// and older movers kept that file, the staged credential files and the
/// logs at the root of the cache volume. A persistent cache PVC outlives
/// every pod, so the first new mover that mounts one removes them. The
/// cache directories stay: the cache is still warm after the upgrade.
#[test]
fn the_scrub_removes_what_older_movers_left_and_keeps_the_caches() {
    let root = tempfile::tempdir().unwrap();
    let at = |p: &str| root.path().join(p);
    for file in [
        "repository.config",
        "repository.config.update-info.json",
        "srepl-source.config",
        "srepl-source.config.kopia-password",
        ".kopiur-session-ready",
    ] {
        std::fs::write(at(file), "secret").unwrap();
    }
    for dir in [
        "creds",
        "logs",
        "cache/contents",
        "srepl-source-cache",
        "lost+found",
    ] {
        std::fs::create_dir_all(at(dir)).unwrap();
    }
    std::fs::write(at("creds/sftp_key"), "secret").unwrap();
    std::fs::write(at("cache/contents/blob"), "cached").unwrap();

    scrub_cache_volume_root(root.path());

    let mut left: Vec<String> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["cache", "lost+found", "srepl-source-cache"]);
    assert!(at("cache/contents/blob").exists(), "the cache must survive");
}

/// Only the mount the controller dedicates to a sized cache volume is
/// scrubbed. A mover started by hand keeps its cache in a directory that
/// may hold anything.
#[test]
fn the_scrub_never_touches_a_directory_that_is_not_the_cache_volume_mount() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("repository.config");
    std::fs::write(&file, "mine").unwrap();
    scrub_legacy_cache_volume(root.path());
    scrub_legacy_cache_volume(std::path::Path::new(kopiur_kopia::env::DEFAULT_CACHE_DIR));
    assert!(file.exists());
}
