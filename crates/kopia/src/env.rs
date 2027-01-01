//! The environment variables kopia itself reads, named once so every caller
//! (the controller's in-process [`crate::KopiaClient`] and the mover `Job` the
//! controller stamps) points at the same writable cache/log/config location.
//!
//! kopia defaults its cache, logs, and config under `$HOME` (`~/.cache/kopia`,
//! `~/.config/kopia/repository.config`). On a distroless `nonroot` image `$HOME`
//! is `/nonexistent`, and the operator runs with a read-only root filesystem, so
//! those defaults are unwritable and every invocation errors with
//! `mkdir /nonexistent: read-only file system`. We redirect all three onto a
//! writable `emptyDir` mounted at [`DEFAULT_CACHE_DIR`].
//!
//! ```
//! use kopiur_kopia::env;
//!
//! assert_eq!(env::CACHE_DIRECTORY_ENV, "KOPIA_CACHE_DIRECTORY");
//! assert_eq!(env::LOG_DIR_ENV, "KOPIA_LOG_DIR");
//! assert_eq!(env::CONFIG_PATH_ENV, "KOPIA_CONFIG_PATH");
//! assert_eq!(env::CHECK_FOR_UPDATES_ENV, "KOPIA_CHECK_FOR_UPDATES");
//! assert_eq!(env::DEFAULT_CACHE_DIR, "/var/cache/kopia");
//! ```

/// kopia's content/metadata cache directory. Content-addressed, so it is safe to
/// share across concurrent invocations.
pub const CACHE_DIRECTORY_ENV: &str = "KOPIA_CACHE_DIRECTORY";

/// Directory kopia writes its CLI/content log files into.
pub const LOG_DIR_ENV: &str = "KOPIA_LOG_DIR";

/// Path to kopia's connection config file (the persisted repository binding).
/// Unlike the cache, this is per-connection state: concurrent connects to
/// *different* repositories must not share one file, or they clobber each other.
pub const CONFIG_PATH_ENV: &str = "KOPIA_CONFIG_PATH";

/// The password kopia opens a connection with: the repository's own on a direct
/// connection, the user's login password on a repository server.
pub const PASSWORD_ENV: &str = "KOPIA_PASSWORD";

/// kopia's update-check switch. Every [`crate::KopiaClient`] defaults it to
/// `"false"` ([`crate::KopiaClientBuilder::build`]): an operator and its movers
/// must make no calls to GitHub. Pods that run kopia outside a client (the
/// controller-stamped `kopia server` Deployment) set it from this name too.
pub const CHECK_FOR_UPDATES_ENV: &str = "KOPIA_CHECK_FOR_UPDATES";

/// The writable base directory both the controller `Deployment` and the mover
/// `Job` mount an `emptyDir` at, and that the binaries default their kopia
/// cache/log/config under. Keep this in sync with the `kopia-cache` volume mount
/// in `deploy/helm/kopiur/templates/deployment.yaml` and in
/// `kopiur_mover::jobs::build_job`.
pub const DEFAULT_CACHE_DIR: &str = "/var/cache/kopia";

/// Where a mover `Job` mounts a SIZED cache volume (a generic ephemeral volume,
/// or a persistent PVC), when it has one.
///
/// It is a mount of its own, not [`DEFAULT_CACHE_DIR`], so that such a volume
/// holds the kopia cache and nothing else. kopia writes the backend
/// credentials in plain text into its config file (`accessKeyID` and
/// `secretAccessKey` for S3, even when they come from the environment), and
/// the mover stages credential files beside it. Those stay on the pod-local
/// `emptyDir` at [`DEFAULT_CACHE_DIR`], which is deleted with the pod. A
/// persistent cache PVC outlives every pod, and its StorageClass can be one a
/// tenant chose.
pub const CACHE_VOLUME_DIR: &str = "/var/cache/kopia-volume";
