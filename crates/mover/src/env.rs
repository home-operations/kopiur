//! The single place that names every environment variable the mover reads
//! (plus the well-known in-pod paths shared with the Job builder).
//!
//! Exposed from the library (not just `main.rs`) because the controller stamps
//! these onto the mover `Job` it creates — both sides reference the same
//! constant so the controller↔mover env contract can't drift.
//!
//! ```
//! use kopiur_mover::env;
//!
//! assert_eq!(env::WORK_SPEC_PATH, "KOPIUR_WORK_SPEC_PATH");
//! assert_eq!(env::KOPIA_BINARY, "KOPIUR_KOPIA_BINARY");
//! assert_eq!(env::RESULT_CONFIGMAP, "KOPIUR_RESULT_CONFIGMAP");
//! // The browse-session readiness marker lives under the writable kopia-cache
//! // mount (the only writable volume on a read-only-root mover pod).
//! assert!(env::READY_MARKER.starts_with(kopiur_kopia::env::DEFAULT_CACHE_DIR));
//! ```

/// The work-spec JSON itself, inline (the controller↔mover contract). The
/// controller embeds the serialized [`crate::workspec::MoverWorkSpec`] directly
/// in the Job's pod env — the run needs exactly ONE Kubernetes object, whose
/// `ttlSecondsAfterFinished` cleans up everything (the per-run work-spec
/// ConfigMap this replaces had no TTL mechanism and leaked one per run,
/// forever). Takes precedence over [`WORK_SPEC_PATH`].
pub const WORK_SPEC: &str = "KOPIUR_WORK_SPEC";

/// Path to a work-spec JSON file — the fallback for [`WORK_SPEC`]: manual
/// `kopiur-mover <path>` invocations, and Jobs created by operator versions
/// that mounted the work spec as a ConfigMap. The mover reads it when
/// [`WORK_SPEC`] is unset (falling back further to `argv[1]`).
pub const WORK_SPEC_PATH: &str = "KOPIUR_WORK_SPEC_PATH";

/// Optional override for the `kopia` binary path (defaults to `kopia` on PATH).
pub const KOPIA_BINARY: &str = "KOPIUR_KOPIA_BINARY";

/// Path to the mounted server work-spec JSON consumed by the `serve` entrypoint
/// (the controller↔mover contract for `spec.server`). The controller sets this on
/// the server `Deployment`; the mover reads it (falling back to `argv[2]`).
pub const SERVER_SPEC_PATH: &str = "KOPIUR_SERVER_SPEC_PATH";

/// UI password env for the `serve` entrypoint's `ServerAuthMode::Password` mode.
/// The controller injects it via a `secretKeyRef` (never argv/ConfigMap); the mover
/// appends it to `kopia server start` at exec time inside the server pod.
pub const SERVER_PASSWORD: &str = "KOPIA_SERVER_PASSWORD";

/// Name of the `ConfigMap` (in the work spec's `targetRef.namespace`) the mover
/// writes its bootstrap result into. Set by the controller only for
/// `BootstrapRepository` runs; absent for backup/restore/delete. The controller
/// reads the result back to drive the `Repository` status + catalog.
pub const RESULT_CONFIGMAP: &str = "KOPIUR_RESULT_CONFIGMAP";

/// The snapshot-replication DESTINATION repository's kopia password. Injected
/// by the controller via a `secretKeyRef` under this dedicated name so it can
/// never collide with the SOURCE's `KOPIA_PASSWORD` (issue #200's prefix rule;
/// the destination's other creds ride `KOPIUR_DEST_`-prefixed env). The
/// replication mover sets it as `KOPIA_PASSWORD` on the destination client
/// only. Re-exported from the api crate so the controller (which stamps it
/// onto the Job) and the mover (which reads it back) share one definition;
/// value pinned by `dest_kopia_password_env_is_stable`.
pub const DEST_KOPIA_PASSWORD: &str = kopiur_api::creds::DEST_KOPIA_PASSWORD_ENV;

/// The `spec.seed` SOURCE repository's kopia password, for a **migrate-mode**
/// seed (issue #380). Injected by the controller via a `secretKeyRef` under this
/// dedicated name so it can never collide with THIS repository's own
/// `KOPIA_PASSWORD` (the source's other creds ride `KOPIUR_SEED_`-prefixed env,
/// the same rule issue #200 set for replication destinations). The seeding mover
/// sets it as `KOPIA_PASSWORD` on the seed-source client only.
///
/// Not read in **blob** mode: a `sync-to` copy inherits the mirror's format and
/// password verbatim, so both sides use this repository's own `KOPIA_PASSWORD`.
/// Re-exported from the api crate so the controller (which stamps it onto the
/// Job) and the mover (which reads it back) share one definition; value pinned
/// by `seed_kopia_password_env_is_stable`.
pub const SEED_KOPIA_PASSWORD: &str = kopiur_api::creds::SEED_KOPIA_PASSWORD_ENV;

/// The file kopia reads extra root CAs from. A kopia server's CA bundle can only be
/// given this way: there is no flag, and kopia does not remember it, so it has to be in
/// the environment of every command, exec'd ones included.
/// [`build_job`](crate::jobs::build_job) sets it whenever the work spec carries a bundle.
pub const SSL_CERT_FILE: &str = "SSL_CERT_FILE";

/// Where the mover writes a kopia server's CA bundle. On the pod-local `emptyDir`, the
/// one writable mount every mover pod has.
pub const SERVER_CA_FILE: &str = "/var/cache/kopia/server-ca.pem";

/// Marker file a `BrowseSession` mover writes once its read-only repository
/// connect succeeded. The session pod's readinessProbe execs `kopiur-mover
/// ready`, which exits 0 iff this file exists — the distroless image has no
/// shell, so the probe re-invokes the mover binary itself. The path sits under
/// the writable kopia-cache volume mount
/// ([`kopiur_kopia::env::DEFAULT_CACHE_DIR`], `/var/cache/kopia`) because that
/// emptyDir is the only writable mount on a read-only-root mover pod.
pub const READY_MARKER: &str = "/var/cache/kopia/.kopiur-session-ready";

#[cfg(test)]
mod tests;
