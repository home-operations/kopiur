//! Real kopia filesystem round-trip integration test.
//!
//! Gated behind the `integration` feature and `#[ignore]` by default so the
//! hermetic `cargo test` never invokes the real binary (the `integration`
//! feature lifts the `#[ignore]`, so it is not needed on the command line).
//! Run with:
//!
//! ```text
//! cargo test -p kopiur-kopia --features integration
//! ```
//!
//! It creates a filesystem repo in a tempdir, snapshots a tempdir with known
//! content, lists (asserts the snapshot appears), restores to another tempdir,
//! and asserts byte-identical content.

#![cfg(unix)]

use std::collections::BTreeMap;

use kopiur_kopia::{
    ConnectOptions, ConnectSpec, KopiaClient, MaintenanceMode, PolicyArgs, PolicyInt,
    RestoreOptions, SnapshotPathKind, SnapshotSource, SyncToOptions, VerifyOptions,
    restore_path_target,
};

mod policy;
mod restore;
mod snapshot_create_and_tags;
mod sync_to;
mod verbs;

/// Build a client whose env isolates kopia state inside `config_dir` so the
/// test never touches the user's real `~/.config/kopia`.
fn isolated_client(config_dir: &std::path::Path) -> KopiaClient {
    KopiaClient::builder()
        .binary("kopia")
        .env("KOPIA_PASSWORD", "test1234")
        .env(
            "KOPIA_CONFIG_PATH",
            config_dir.join("repository.config").display().to_string(),
        )
        .env(
            "KOPIA_CACHE_DIRECTORY",
            config_dir.join("cache").display().to_string(),
        )
        .env(
            "KOPIA_LOG_DIR",
            config_dir.join("logs").display().to_string(),
        )
        // Suppress the GitHub update check via env (it's a per-subcommand flag,
        // not a global one, so it can't go in common_args).
        .env("KOPIA_CHECK_FOR_UPDATES", "false")
        .build()
}
