//! The mover's command-line surface: `ready` / `serve [path]` subcommands plus
//! the run-once default mode, with `KOPIUR_*` env fallback for the flags.
//!
//! The argv shapes are a deployed-cluster contract — pod specs already stamped
//! into running clusters invoke this binary as `kopiur-mover` (run-once Job,
//! spec path via `KOPIUR_WORK_SPEC_PATH`), `kopiur-mover serve` (server
//! Deployment, spec path via `KOPIUR_SERVER_SPEC_PATH`) and `kopiur-mover
//! ready` (browse-session readinessProbe). Every one of those must keep
//! parsing byte-identically; the tests in `cli/tests.rs` are the regression guard.
//!
//! The two spec paths deliberately do NOT use `#[arg(env)]`: their positional
//! → env fallback stays manual (in `main.rs`'s `resolve_work_spec` and
//! `flow/serve.rs`'s `server_spec_path` helpers), which preserves the exact argv > env
//! precedence and keeps env-filled positionals out of clap's
//! positional-vs-subcommand resolution.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::env::{KOPIA_BINARY, RESULT_CONFIGMAP};

/// The mover binary's command line. No subcommand = a run-once operation
/// (snapshot/restore/delete/bootstrap/maintenance/verify/replicate/pin): the
/// *operation* is selected by the work-spec JSON, never by argv.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "kopiur-mover",
    version,
    about = "Kopiur mover: runs kopia work (backup/restore/bootstrap/…) inside a Job pod"
)]
pub struct MoverCli {
    /// `ready` / `serve`; absent = run-once mode.
    #[command(subcommand)]
    pub command: Option<MoverCommand>,

    /// Path to the work-spec JSON for a run-once invocation
    /// (falls back to $KOPIUR_WORK_SPEC_PATH).
    #[arg(value_name = "WORK_SPEC_PATH")]
    pub work_spec: Option<PathBuf>,

    /// Override for the kopia binary path (default: `kopia` on PATH).
    // `global` so `kopiur-mover serve --kopia-binary …` also works; the env
    // var applies to every mode today.
    #[arg(long, env = KOPIA_BINARY, global = true)]
    pub kopia_binary: Option<String>,

    /// ConfigMap the bootstrap result is written into (set by the controller
    /// for BootstrapRepository runs only).
    // `global` (not run-once-scoped) so a set KOPIUR_RESULT_CONFIGMAP env can
    // never conflict with a subcommand invocation.
    #[arg(long, env = RESULT_CONFIGMAP, global = true)]
    pub result_configmap: Option<String>,
}

impl MoverCli {
    /// The kopia-binary override, with an empty value meaning "unset" (an
    /// empty `KOPIUR_KOPIA_BINARY` must not become an empty program path).
    pub fn kopia_binary(&self) -> Option<&str> {
        self.kopia_binary.as_deref().filter(|s| !s.is_empty())
    }

    /// The bootstrap-result ConfigMap name, with an empty value meaning
    /// "unset" (preserves the pre-clap `!n.is_empty()` filter).
    pub fn result_configmap(&self) -> Option<&str> {
        self.result_configmap.as_deref().filter(|s| !s.is_empty())
    }
}

/// The mover's non-run-once entrypoints. Derived subcommand names (`ready`,
/// `serve`) are byte-identical to the argv already baked into deployed pod
/// specs — renaming a variant breaks running clusters.
#[derive(Debug, Clone, Subcommand)]
pub enum MoverCommand {
    /// Browse-session readiness probe: exit 0 iff the session marker exists.
    Ready,
    /// Long-lived kopia web-UI server (connect, then exec `kopia server start`).
    Serve {
        /// Path to the server work-spec JSON
        /// (falls back to $KOPIUR_SERVER_SPEC_PATH).
        #[arg(value_name = "SERVER_SPEC_PATH")]
        spec: Option<PathBuf>,
    },
}

#[cfg(test)]
mod tests;
