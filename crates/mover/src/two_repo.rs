//! Two-repository plumbing shared by the flows that hold a SECOND kopia
//! repository open beside the work spec's own: the migrate-mode Repository seed
//! and snapshot replication. Both dress the second repository's client with a
//! credential overlay, read its password from a dedicated env var, and prove its
//! password was persisted beside its config before `kopia snapshot migrate`
//! reopens it.

use kopiur_kopia::KopiaClientBuilder;
use tracing::error;

use crate::bootstrap::BootstrapResult;
use crate::error::{KopiaOp, MoverError, Result};

/// Apply a credential overlay to a client builder: SET every `Some` value and
/// UNSET every `None` key, so a credential the other repository's flow left in
/// the pod env can never silently authenticate this one. Shared by the seed
/// source and the snapshot-replication destination.
pub fn apply_env_overlay(
    builder: KopiaClientBuilder,
    overlay: impl IntoIterator<Item = (String, Option<String>)>,
) -> KopiaClientBuilder {
    overlay
        .into_iter()
        .fold(builder, |b, (key, value)| match value {
            Some(v) => b.env(key, v),
            None => b.env_remove(key),
        })
}

/// A second repository's kopia password from its dedicated env var (`key`).
/// Absent or empty is `missing(key)`: without it kopia would open that
/// repository with THIS repository's password and fail as a confusing
/// `AuthFailure` against a repository the operator never touched.
pub fn required_env_password(
    key: &'static str,
    missing: impl FnOnce(&'static str) -> MoverError,
) -> Result<String> {
    match std::env::var(key) {
        Ok(v) if !v.is_empty() => Ok(v),
        _ => Err(missing(key)),
    }
}

/// Prove a two-repository flow's source password was PERSISTED beside
/// `config_path`, which is what `snapshot migrate --source-config` reads.
/// Shared by the migrate-mode seed and snapshot replication.
///
/// Probe polarity (pinned by the replication integration test): env
/// `KOPIA_PASSWORD` WINS over the persisted password on a normal open, while
/// migrate's source open reads the PERSISTED password FIRST, so the only probe
/// that proves the migrate will authenticate is `repository status` with
/// `KOPIA_PASSWORD` removed. `builder` must be the SAME one the source connect
/// used (same config and storage credentials); only the password differs.
///
/// On failure returns the typed error plus the actionable what/why/fix message
/// each caller reports (the seed result body, the replication status PATCH),
/// boxed because the pair is large (`clippy::result_large_err`).
pub async fn probe_persisted_password(
    builder: KopiaClientBuilder,
    config_path: &str,
    op: KopiaOp,
) -> std::result::Result<(), Box<(MoverError, String)>> {
    let probe = builder
        .env_remove(kopiur_api::creds::KOPIA_PASSWORD_ENV)
        .build();
    let source = match probe.repository_status().await {
        Ok(_) => return Ok(()),
        Err(source) => source,
    };
    let err = MoverError::Kopia { op, source };
    let msg = format!(
        "{err}. The saved source password in {config_path} does not open the source \
         repository, so `kopia snapshot migrate` would fail. Fix: check the source \
         repository's encryption Secret"
    );
    error!("{msg}");
    Err(Box::new((err, msg)))
}

/// The seed result body for a failed persisted-password probe: the typed
/// failure, with the probe's actionable message in place of the bare error.
pub fn seed_probe_failure(err: &MoverError, msg: String) -> BootstrapResult {
    let mut result = BootstrapResult::from_mover_error(err);
    if let Some(failure) = result.failure.as_mut() {
        failure.message = msg;
    }
    result
}
