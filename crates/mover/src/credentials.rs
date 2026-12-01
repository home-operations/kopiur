//! Materialize file-based backend credentials from the mover's environment.
//!
//! Most backends authenticate via environment variables that kopia reads
//! directly (S3 `AWS_*`, Azure `AZURE_*`, B2 `B2_*`, WebDAV `KOPIA_WEBDAV_*`) —
//! those reach kopia automatically because the mover Job loads the credentials
//! Secret with `envFrom` and the kopia subprocess inherits the ambient env.
//!
//! Three backends, however, need their credentials as **files** that no kopia
//! env var can supply:
//!
//! | Backend | Env key the mover reads | kopia flag it becomes |
//! |---------|-------------------------|-----------------------|
//! | SFTP    | [`SFTP_KEY_DATA_ENV`]      | `--keyfile`            |
//! | SFTP    | [`SFTP_KNOWN_HOSTS_ENV`]   | `--known-hosts`        |
//! | GCS     | [`GCS_CREDENTIALS_ENV`]    | `--credentials-file`   |
//! | rclone  | [`RCLONE_CONFIG_ENV`]      | `--rclone-args=--config=…` |
//!
//! kopia's SFTP/GCS/rclone flags have no environment-variable forms, and a
//! Secret key like `ssh-privatekey` is not a valid C-identifier so `envFrom`
//! would silently drop it. So we standardize on valid-identifier env keys, have
//! the mover write each value to a private file under the writable cache
//! `emptyDir`, and point the matching [`ConnectSpec`] field at it. Secrets reach
//! kopia as a file path on argv — never the secret value itself (ADR §4.10).
//!
//! [`materialize`] is pure except for the file writes into the caller-supplied
//! `staging_dir`, and is exhaustive over [`ConnectSpec`] so a new backend cannot
//! compile until its credential story is decided here.

use std::collections::BTreeMap;
use std::path::Path;

use kopiur_api::creds::{DEST_ENV_PREFIX, SEED_ENV_PREFIX};
use kopiur_kopia::ConnectSpec;
use tracing::info;

use crate::error::{MoverError, Result};

/// SFTP private key (PEM), read from the credentials Secret → `--keyfile`.
pub const SFTP_KEY_DATA_ENV: &str = "KOPIA_SFTP_KEY_DATA";
/// SFTP `known_hosts` entries, read from the credentials Secret → `--known-hosts`.
pub const SFTP_KNOWN_HOSTS_ENV: &str = "KOPIA_SFTP_KNOWN_HOSTS";
/// GCS service-account key JSON, read from the credentials Secret →
/// `--credentials-file`.
pub const GCS_CREDENTIALS_ENV: &str = "KOPIA_GCS_CREDENTIALS";
/// rclone `rclone.conf` contents, read from the config Secret → rclone `--config`.
pub const RCLONE_CONFIG_ENV: &str = "KOPIA_RCLONE_CONFIG";
/// Google Drive service-account key JSON, read from the credentials Secret →
/// `--credentials-file`.
pub const GDRIVE_CREDENTIALS_ENV: &str = "KOPIA_GDRIVE_CREDENTIALS";

/// Filenames written under the staging dir. Stable so the (single-op) mover pod
/// is deterministic and the paths are easy to reason about in logs.
const SFTP_KEY_FILE: &str = "sftp_key";
const SFTP_KNOWN_HOSTS_FILE: &str = "known_hosts";
const GCS_CREDS_FILE: &str = "gcs-credentials.json";
const RCLONE_CONF_FILE: &str = "rclone.conf";
const GDRIVE_CREDS_FILE: &str = "gdrive-credentials.json";

/// Write any file-based backend credentials present in the environment into
/// `staging_dir`, pointing the matching [`ConnectSpec`] field at the written
/// file. Backends whose credentials flow purely via env (or that have none) are
/// no-ops. Exhaustive over [`ConnectSpec`] (ADR §5.5).
///
/// The caller passes a writable directory (in the mover Job this is under the
/// kopia-cache `emptyDir`); files are created `0600`.
pub fn materialize(connect: &mut ConnectSpec, staging_dir: &Path) -> Result<()> {
    materialize_with(connect, staging_dir, &|key| std::env::var(key).ok())
}

/// [`materialize`] with a caller-supplied credential lookup instead of the
/// process environment. The `kubectl kopiur browse --local` transport uses this
/// with the Secret's key/value map directly, so the workstation process never
/// has to mutate its own environment (and the SFTP/GCS/rclone file-credential
/// story stays byte-identical between the mover pod and `--local`).
pub fn materialize_with(
    connect: &mut ConnectSpec,
    staging_dir: &Path,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    match connect {
        ConnectSpec::Sftp {
            keyfile,
            known_hosts,
            ..
        } => {
            if let Some(path) =
                write_cred_file(SFTP_KEY_DATA_ENV, staging_dir, SFTP_KEY_FILE, lookup)?
            {
                *keyfile = Some(path);
            }
            if let Some(path) = write_cred_file(
                SFTP_KNOWN_HOSTS_ENV,
                staging_dir,
                SFTP_KNOWN_HOSTS_FILE,
                lookup,
            )? {
                *known_hosts = Some(path);
            }
        }
        ConnectSpec::Gcs {
            credentials_file, ..
        } => {
            if let Some(path) =
                write_cred_file(GCS_CREDENTIALS_ENV, staging_dir, GCS_CREDS_FILE, lookup)?
            {
                *credentials_file = Some(path);
            }
        }
        ConnectSpec::Rclone { config_file, .. } => {
            if let Some(path) =
                write_cred_file(RCLONE_CONFIG_ENV, staging_dir, RCLONE_CONF_FILE, lookup)?
            {
                *config_file = Some(path);
            }
        }
        ConnectSpec::Gdrive {
            credentials_file, ..
        } => {
            if let Some(path) = write_cred_file(
                GDRIVE_CREDENTIALS_ENV,
                staging_dir,
                GDRIVE_CREDS_FILE,
                lookup,
            )? {
                *credentials_file = Some(path);
            }
        }
        ConnectSpec::S3 {
            ambient_credentials,
            ..
        } => {
            // Workload identity: nothing to materialize, but warn when the
            // ambient chain has no env hints — without web-identity/container
            // credentials, minio-go's last resort is the EC2 metadata service,
            // and on a non-EC2 node that dial can hang until the Job deadline
            // with no useful error. The warning makes the misconfiguration
            // (an SA without its cloud federation) findable in the pod log.
            if *ambient_credentials && !ambient_aws_hints_present(&|key| lookup(key)) {
                tracing::warn!(
                    "auth.workloadIdentity is set but none of {} is in the environment; kopia \
                     will fall back to the EC2 metadata service, which hangs off EC2. Fix: check \
                     the ServiceAccount's eks.amazonaws.com/role-arn annotation or EKS Pod \
                     Identity association",
                    AMBIENT_AWS_HINT_ENVS.join(", ")
                );
            }
        }
        // Env-only or credential-free backends: nothing to materialize. Listed
        // explicitly (no `_`) so a new backend forces a decision here.
        ConnectSpec::Filesystem { .. }
        | ConnectSpec::Azure { .. }
        | ConnectSpec::B2 { .. }
        | ConnectSpec::WebDav { .. }
        | ConnectSpec::FromConfig { .. }
        | ConnectSpec::Server { .. } => {}
    }
    Ok(())
}

/// The env vars whose presence means the AWS ambient credential chain has a
/// fast (non-IMDS) source: the IRSA web-identity token, the ECS/EKS container
/// credentials endpoint, or EKS Pod Identity. Exactly the hints the cloud's
/// identity webhooks inject.
pub const AMBIENT_AWS_HINT_ENVS: &[&str] = &[
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
];

/// Whether any [`AMBIENT_AWS_HINT_ENVS`] is set (non-empty) per `lookup`. Pure
/// so the warn-on-missing-federation decision is unit-testable.
pub fn ambient_aws_hints_present(lookup: &dyn Fn(&str) -> Option<String>) -> bool {
    AMBIENT_AWS_HINT_ENVS
        .iter()
        .any(|k| lookup(k).is_some_and(|v| !v.is_empty()))
}

/// The credential lookup for a SECOND backend in a two-repository mover flow,
/// whose credentials ride `prefix`-prefixed env vars so they cannot collide with
/// the ambient repository's identically-named ones (issue #200): file-based
/// creds and static keys come from the prefixed env, but the ambient AWS chain
/// *hints* stay UNPREFIXED — they belong to the pod's ServiceAccount (a
/// workload-identity backend), not to a credential Secret, so a prefixed lookup
/// would spuriously report them missing.
///
/// `raw` reads the underlying environment (`|k| std::env::var(k).ok()` in the
/// mover; a map in tests). The two prefixes in use are
/// `kopiur_api::creds::DEST_ENV_PREFIX` (a replication destination) and
/// `kopiur_api::creds::SEED_ENV_PREFIX` (a `spec.seed` source); see
/// [`dest_materialize_lookup`] / [`seed_materialize_lookup`].
pub fn prefixed_materialize_lookup(
    prefix: &str,
    key: &str,
    raw: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if AMBIENT_AWS_HINT_ENVS.contains(&key) {
        raw(key)
    } else {
        raw(&format!("{prefix}{key}"))
    }
}

/// Build a subprocess environment overlay that gives `spec`'s backend its own
/// credentials: for each credential env var the backend reads directly
/// ([`ConnectSpec::direct_credential_env_names`]), take its `prefix`-prefixed
/// value (`Some` → set the plain name) or `None` (→ unset it, so a credential
/// the backend does not provide — e.g. a stale `AWS_SESSION_TOKEN` belonging to
/// the OTHER repository — cannot leak into its auth).
///
/// The already-connected repository's storage credentials are persisted in the
/// kopia config at connect time, so overriding the plain names for a subprocess
/// cannot disturb reads of it. That property is what makes the overlay
/// **invertible**: replication overlays the DESTINATION onto a source connect
/// (`prefix = KOPIUR_DEST_`), while a blob seed connects the SOURCE with
/// `KOPIUR_SEED_` creds and overlays THIS repository's plain ones back on for
/// the `sync-to` — see [`plain_env_overlay`].
pub fn prefixed_env_overlay(
    prefix: &str,
    spec: &ConnectSpec,
    raw: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, Option<String>> {
    spec.direct_credential_env_names()
        .iter()
        .map(|name| ((*name).to_string(), raw(&format!("{prefix}{name}"))))
        .collect()
}

/// [`prefixed_materialize_lookup`] for a replication **destination**
/// ([`DEST_ENV_PREFIX`]). Byte-compatible with the pre-generalization function.
pub fn dest_materialize_lookup(key: &str, raw: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    prefixed_materialize_lookup(DEST_ENV_PREFIX, key, raw)
}

/// [`prefixed_env_overlay`] for a replication **destination**
/// ([`DEST_ENV_PREFIX`]). Byte-compatible with the pre-generalization function.
pub fn dest_env_overlay(
    dest: &ConnectSpec,
    raw: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, Option<String>> {
    prefixed_env_overlay(DEST_ENV_PREFIX, dest, raw)
}

/// [`prefixed_materialize_lookup`] for a `spec.seed` **source**
/// ([`SEED_ENV_PREFIX`], issue #380). A repository can be both a seed target and
/// a replication source, so the two prefixes are deliberately disjoint (pinned
/// by `kopiur_api::creds`'s `seed_and_dest_prefixes_are_disjoint`).
pub fn seed_materialize_lookup(key: &str, raw: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    prefixed_materialize_lookup(SEED_ENV_PREFIX, key, raw)
}

/// [`prefixed_env_overlay`] for a `spec.seed` **source** ([`SEED_ENV_PREFIX`]).
/// Applied to the seed client's whole environment (not one subprocess), because
/// that client's every invocation talks to the seed source.
pub fn seed_env_overlay(
    source: &ConnectSpec,
    raw: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, Option<String>> {
    prefixed_env_overlay(SEED_ENV_PREFIX, source, raw)
}

/// The INVERSE overlay: restore the ambient (unprefixed) credentials of `spec`'s
/// backend for one subprocess, undoing a client-level prefixed overlay.
///
/// A blob-mode seed is the mirror image of replication: the connected side is
/// the seed SOURCE (opened with `KOPIUR_SEED_`-prefixed creds), and the
/// `sync-to` destination is THIS repository, whose credentials arrive plain. So
/// the sync-to subprocess needs each of this repository's direct credential
/// vars set back to its ambient value — `None` for one the repository does not
/// provide, which unsets the seed source's copy rather than letting it leak
/// into the write side.
///
/// Implemented as [`prefixed_env_overlay`] with an EMPTY prefix, so the "read
/// the value, or unset the name" rule has exactly one implementation.
pub fn plain_env_overlay(
    spec: &ConnectSpec,
    raw: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, Option<String>> {
    prefixed_env_overlay("", spec, raw)
}

/// If `lookup(env_key)` yields a non-empty value, write it to
/// `staging_dir/file_name` with mode `0600` and return the file path (as the
/// `String` the connect spec holds). Returns `Ok(None)` when the key is
/// unset/empty (the credential simply isn't provided this way).
fn write_cred_file(
    env_key: &'static str,
    staging_dir: &Path,
    file_name: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>> {
    let value = match lookup(env_key) {
        Some(v) if !v.is_empty() => v,
        _ => return Ok(None),
    };
    std::fs::create_dir_all(staging_dir).map_err(|source| MoverError::CredentialStagingDir {
        path: staging_dir.to_path_buf(),
        source,
    })?;
    let path = staging_dir.join(file_name);
    write_private(&path, value.as_bytes()).map_err(|source| MoverError::CredentialWrite {
        env_key,
        path: path.clone(),
        source,
    })?;
    info!(env = env_key, path = %path.display(), "wrote backend credential file");
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// Write `bytes` to `path`, creating/truncating it with mode `0600` so the
/// private key / credentials are not group/world readable.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    // Re-assert the mode in case the file pre-existed with a wider mode.
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(())
}

#[cfg(test)]
mod tests;
