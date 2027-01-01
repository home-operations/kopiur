//! Real-kopia integration test for the epoch-parameter floors the admission webhook
//! enforces (issue #458).
//!
//! Gated behind the `integration` feature and `#[ignore]` by default so the hermetic
//! `cargo test` never invokes the real binary (the `integration` feature lifts the
//! `#[ignore]`, so it is not needed on the command line):
//!
//! ```text
//! cargo test -p kopiur-kopia --features integration --test integration_epoch_floors
//! ```
//!
//! The kopia binary comes from mise's PATH — the SAME pin (`v0.23.1`) the mover image
//! ships — so a Renovate bump moves both and this test fails loudly on semantic drift.
//! That is the whole point: the epoch floors behind
//! `kopiur_api::validate::validate_repository_parameters` (the private `epoch_floor_errors`
//! in `crates/api/src/validate/repository/parameters.rs`) QUOTE kopia's error strings back to the user,
//! and a quote nobody checks is a lie waiting to happen.
//!
//! What it pins against kopia 0.23.1:
//!
//! * **Every floor the webhook enforces is genuinely kopia's**, with the exact error text
//!   the admission message quotes: `advance-on-count` < 10 → "epoch advance on count too
//!   low"; `advance-on-size-mb` < 1 → "epoch advance on size too low";
//!   `checkpoint-frequency` < 1 → "invalid epoch range compaction period";
//!   `min-duration` < 10m → "minimum epoch duration too low"; `refresh-frequency` whose
//!   3x exceeds the cleanup safety margin → "invalid cleanup safety margin, must be at
//!   least 3x epoch refresh frequency".
//! * **`set-parameters` MERGES, then validates the whole set** — the finding that makes
//!   #458 a data problem rather than a cosmetic one. Sending one out-of-range value
//!   together with a perfectly legal one refuses the ENTIRE call and the legal one is
//!   discarded with it. That is exactly what happened to the reporter: they declared
//!   `advanceOnCount: 5` + `advanceOnSizeMiB: 2` next to a legal `minDuration`, and the
//!   `minDuration` never landed either.
//! * **`minDuration: 10m` declared ALONE always fails**, even though 10m is exactly
//!   kopia's absolute floor: the repository's untouched 20m refresh makes 20m x 3 = 60m
//!   the effective bound. Declaring a small enough `refreshFrequency` alongside it makes
//!   the identical 10m succeed. This is why the webhook's floor is
//!   `max(10m, 3 x refreshFrequency-or-kopia's-20m-default)` and why its fix text offers
//!   both branches.
//! * **kopia's CLI silently DROPS a `0`** on these integer flags: it reports `no changes`
//!   and the repository keeps its old value. A `0` is therefore the worst possible
//!   outcome — it looks like it applied — which is why the webhook rejects it rather than
//!   treating it as "leave this alone".
//! * **The reporter's values, corrected, actually apply and are visible** in
//!   `repository status --json`.
//! * **A zero DURATION is dropped exactly like a zero integer**, which is the hole the first
//!   pass at #458 left open: `refreshFrequency` had a ceiling but no floor, so `0s` was
//!   admitted, silently applied nothing, and would then read as permanent drift on every
//!   bootstrap.
//! * **The 80m ceiling's assumption is an assumption.** kopia's CLI exposes
//!   `--epoch-cleanup-safety-margin` (kopiur has no field for it), and with the margin
//!   raised to 23h a 90m refresh is genuinely accepted — so the ceiling can reject a call
//!   kopia would allow. The admission message says so and points at the mirrored live value
//!   rather than claiming the 4h default as fact.
//! * **`maintenance set --owner` does not rewrite `schedule.runs`.** Load-bearing for the
//!   before/after run-delta work that builds on this: if setting the owner also rewrote
//!   the run history, a delta taken across an owner restamp would be meaningless.
//!   Asserted BYTE-exactly on kopia's own emitted JSON, and for both the `--owner me`
//!   no-op and a genuine owner change.

#![cfg(unix)]

use kopiur_kopia::client::SetParametersArgs;
use kopiur_kopia::{ConnectSpec, DirectClient, KopiaClient, MaintenanceMode};

mod epoch_parameter_floors;
mod maintenance_owner;

const PASSWORD: &str = "epoch-floors-pass";
const MIB: i64 = 1_048_576;

/// kopia's shipped defaults for the parameters this test touches. The floors must be
/// stated against these, because `set-parameters` validates the MERGE of what you send
/// with what the repository already has — so "the untouched value" is a premise of every
/// single-flag call below.
const KOPIA_DEFAULT_ADVANCE_ON_COUNT: i64 = 20;
const KOPIA_DEFAULT_CHECKPOINT_FREQUENCY: i64 = 7;

fn config_path(config_dir: &std::path::Path) -> String {
    config_dir.join("repository.config").display().to_string()
}

/// A client whose kopia state is isolated inside `config_dir`, same pattern as
/// `integration_set_client_throttle.rs`.
fn isolated_client(config_dir: &std::path::Path) -> KopiaClient {
    KopiaClient::builder()
        .binary("kopia")
        .env("KOPIA_PASSWORD", PASSWORD)
        .env("KOPIA_CONFIG_PATH", config_path(config_dir))
        .env(
            "KOPIA_CACHE_DIRECTORY",
            config_dir.join("cache").display().to_string(),
        )
        .env(
            "KOPIA_LOG_DIR",
            config_dir.join("logs").display().to_string(),
        )
        .env("KOPIA_CHECK_FOR_UPDATES", "false")
        .build()
}

/// A fresh filesystem repository with kopia's default parameters, plus its client.
async fn fresh_repo() -> (DirectClient, tempfile::TempDir, tempfile::TempDir) {
    let repo = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let client = isolated_client(cfg.path())
        .repository_create(
            &ConnectSpec::Filesystem {
                path: repo.path().to_path_buf(),
            },
            Default::default(),
            &Default::default(),
        )
        .await
        .expect("repository create");
    (client, repo, cfg)
}

/// The epoch parameters the repository ACTUALLY reports. Every assertion about what did or
/// did not apply reads through here rather than trusting the CLI's exit code.
async fn observed(client: &DirectClient) -> kopiur_kopia::model::EpochParameters {
    client
        .repository_status()
        .await
        .expect("repository status")
        .content_format
        .epoch_parameters
        .expect("a v3-format repository reports contentFormat.epochParameters")
}

/// Run `kopia repository set-parameters <flag>` with the flag and its value JOINED by `=`,
/// and return the combined output of the expected failure.
///
/// Needed because [`SetParametersArgs::args()`] emits the flag and value as two separate
/// argv entries, which kopia's parser cannot accept for a negative number (see step 2a).
/// The `=` form is the only way to put a negative value in front of kopia's range
/// validation — which is what the admission messages quote, so it has to be checkable.
fn raw_set_parameters_err(config_dir: &std::path::Path, flag: &str) -> String {
    let out = std::process::Command::new("kopia")
        .args(["repository", "set-parameters", flag])
        .env("KOPIA_PASSWORD", PASSWORD)
        .env("KOPIA_CONFIG_PATH", config_path(config_dir))
        .env("KOPIA_CACHE_DIRECTORY", config_dir.join("cache"))
        .env("KOPIA_LOG_DIR", config_dir.join("logs"))
        .env("KOPIA_CHECK_FOR_UPDATES", "false")
        .output()
        .expect("run kopia repository set-parameters");
    assert!(
        !out.status.success(),
        "{flag} was expected to FAIL, but kopia accepted it: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}
