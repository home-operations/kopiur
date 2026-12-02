use super::*;

// --- regression (#store-sync): the mass-deletion breaker gates destructive
// deletion on `*_synced`. It used to be flipped by a spawned
// `wait_until_ready()` getter on the same `Controller::store()` the applier
// already awaits — a second getter on kube-rs's single-waker `DelayedInit`
// that loses the waker race and hangs forever, so the flag never flipped and
// EVERY external destructive deletion deferred (`StoresNotSynced`) forever. It
// is now flipped from the reconcile (proof the reflector synced) via this
// idempotent helper. ---
#[test]
fn mark_synced_flips_false_to_true_and_is_idempotent() {
    let flag = AtomicBool::new(false);
    assert!(!flag.load(Ordering::Acquire));
    mark_synced(&flag, "Snapshot");
    assert!(
        flag.load(Ordering::Acquire),
        "the first mark must flip false -> true (the reconcile-driven synced signal)"
    );
    // A second call keeps it true (and takes the cheap already-synced fast path).
    mark_synced(&flag, "Snapshot");
    assert!(
        flag.load(Ordering::Acquire),
        "mark_synced must be idempotent — stay true on repeat reconciles"
    );
}

// --- regression: the controller's in-process kopia inherited no writable
// cache/log/config dir, so on a read-only rootfs with $HOME=/nonexistent
// every `repository connect/create` failed with
// `mkdir /nonexistent: read-only file system` and could never persist its
// config. The factory must pin all three onto the writable base. ---

fn base() -> PathBuf {
    std::env::temp_dir().join("kopiur-factory-test")
}

// --- regression (apiserver-outage EMFILE fix): factory-built kopia clients
// ran with NO subprocess timeout, so a hung backend (dead NFS mount, stuck
// object store) pinned its reconcile slot forever. Unbounded reconcile
// concurrency hid this (only that one object wedged); with the per-controller
// reconcile cap, a few hung subprocesses would starve a WHOLE controller —
// the cap and this timeout must exist together. ---
#[test]
fn factory_built_clients_carry_the_subprocess_timeout() {
    let client = KopiaClientFactory::new().with_cache_dir(base()).build([]);
    assert_eq!(
        client.default_timeout(),
        Some(crate::config::KOPIA_SUBPROCESS_TIMEOUT),
        "every factory-built kopia client must be time-bounded so a hung \
             backend cannot pin a reconcile slot"
    );
}

#[test]
fn build_injects_kopia_cache_log_and_config_env() {
    let b = base();
    let client = KopiaClientFactory::new().with_cache_dir(&b).build([]);
    let env = client.common_env();

    assert_eq!(
        env.get(kopia_env::CACHE_DIRECTORY_ENV),
        Some(&b.join("cache").to_string_lossy().into_owned())
    );
    assert_eq!(
        env.get(kopia_env::LOG_DIR_ENV),
        Some(&b.join("logs").to_string_lossy().into_owned())
    );
    assert!(
        env.get(kopia_env::CONFIG_PATH_ENV)
            .expect("config path env set")
            .starts_with(&b.join("conn-").to_string_lossy().into_owned()),
        "config path should live under the cache base"
    );
    // The update-check suppression is still applied (the kopia builder's default).
    assert_eq!(
        env.get(kopia_env::CHECK_FOR_UPDATES_ENV)
            .map(String::as_str),
        Some("false")
    );
}

#[test]
fn build_gives_each_client_a_distinct_config_path_but_shares_the_cache() {
    let factory = KopiaClientFactory::new().with_cache_dir(base());
    let a = factory.build([]);
    let b = factory.build([]);

    // Per-connection config files must differ so concurrent connects to
    // different repositories can't clobber each other's binding.
    assert_ne!(
        a.common_env().get(kopia_env::CONFIG_PATH_ENV),
        b.common_env().get(kopia_env::CONFIG_PATH_ENV)
    );
    // The content-addressed cache is safe to share.
    assert_eq!(
        a.common_env().get(kopia_env::CACHE_DIRECTORY_ENV),
        b.common_env().get(kopia_env::CACHE_DIRECTORY_ENV)
    );
}

#[test]
fn build_passes_through_caller_env() {
    let client = KopiaClientFactory::new()
        .with_cache_dir(base())
        .build([("KOPIA_PASSWORD".to_string(), "s3cr3t".to_string())]);
    assert_eq!(
        client
            .common_env()
            .get("KOPIA_PASSWORD")
            .map(String::as_str),
        Some("s3cr3t")
    );
}

#[test]
fn default_factory_uses_the_shared_cache_base() {
    let client = KopiaClientFactory::new().build([]);
    assert!(
        client
            .common_env()
            .get(kopia_env::CACHE_DIRECTORY_ENV)
            .expect("cache env set")
            .starts_with(kopia_env::DEFAULT_CACHE_DIR)
    );
}

// --- the synced-store gate: published AND synced, or None (fail-safe) ---
#[test]
fn synced_store_requires_both_published_and_flag() {
    let cell: OnceLock<Store<kopiur_api::Snapshot>> = OnceLock::new();
    let flag = AtomicBool::new(false);
    assert!(stores::synced(&cell, &flag).is_none(), "unset + cold");
    flag.store(true, Ordering::Release);
    assert!(
        stores::synced(&cell, &flag).is_none(),
        "unset, even if the flag says synced"
    );
    flag.store(false, Ordering::Release);
    let (store, _writer) = kube::runtime::reflector::store::<kopiur_api::Snapshot>();
    assert!(cell.set(store).is_ok());
    assert!(stores::synced(&cell, &flag).is_none(), "published but cold");
    flag.store(true, Ordering::Release);
    assert!(
        stores::synced(&cell, &flag).is_some(),
        "the only trustworthy case"
    );
}
