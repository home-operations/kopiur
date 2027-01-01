//! The `tokio::process`-based kopia client.
//!
//! `KopiaClient` is controller-agnostic: it knows how to invoke the `kopia`
//! binary, stream its output, and parse the trailing JSON on stdout into the
//! typed [`crate::model`] structs. It has **no** kube/k8s-openapi dependency
//! (SKILL "keep it controller-agnostic").
//!
//! Per ADR §5.4, kopia prints progress to **stderr** and the `--json` result to
//! **stdout**. We capture both: stdout is parsed as JSON, stderr is retained so
//! a failure can carry the tail of the real error message.
//!
//! Secrets (the repository password) are passed via the environment
//! (`KOPIA_PASSWORD`), never on argv, so they never leak into process listings
//! or error messages. The one flag kopia offers no better way for
//! (`--server-password`) is a secret argument, see `arg`.
//!
//! ## Unconnected client, connected sessions
//!
//! [`KopiaClient`] can only connect or create. Doing so returns a session, and the
//! verbs live there, on the least capable type that supports them:
//!
//! | | Read | Write (derefs to the read session) |
//! |---|---|---|
//! | repository storage | [`DirectReadClient`] | [`DirectClient`] |
//! | repository server | [`ServerReadClient`] | [`ServerClient`] |
//!
//! Verbs both routes support are on [`ReadSession`] and [`WriteSession`], generic over
//! the [`Route`]. Verbs that need the storage itself (throttling, maintenance,
//! parameters, `sync-to`, hosting a server) are on the direct sessions only.
//!
//! The code is split by verb family — each submodule adds its own `impl` blocks next
//! to the option types and pure argv builders of that family:
//!
//! * `connected` — the session types; `direct`/`server_session` — obtaining one;
//! * `connect`/`backend` — how to reach a repository ([`ConnectSpec`]) and
//!   its per-backend argv; `repository` — status/throttle/parameters;
//! * `snapshot`, `restore`, `policy`, `maintenance`, `replicate`
//!   (`sync-to` + `snapshot migrate`), `server` (hosting the web UI);
//! * process plumbing: `process` (spawn/run/parse), `stdin` (stdin-fed
//!   snapshots), `streaming` (byte-for-byte stdout), `output`, and `arg`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

mod arg;
mod backend;
mod connect;
mod connected;
mod direct;
mod maintenance;
mod output;
mod policy;
mod policy_inventory;
mod process;
mod replicate;
mod repository;
mod restore;
mod server;
mod server_session;
mod snapshot;
mod stdin;
mod streaming;

pub use connect::{CacheTuning, ConnectOptions, ConnectSpec};
use connected::Endpoint;
pub use connected::{DirectRoute, ReadSession, Route, ServerRoute, WriteSession};
pub use direct::{DirectClient, DirectReadClient};
pub use maintenance::MaintenanceMode;
pub use policy::{
    PolicyArgs, PolicyInt, policy_replace_argv, policy_set_argv, split_policy_scopes,
};
pub use replicate::{MigrateReport, MigrateSources, SnapshotMigrateOptions, SyncToOptions};
pub use repository::{CreateOptions, SetParametersArgs, ThrottleArgs};
pub use restore::{RestoreOptions, SnapshotPathKind, restore_path_target};
pub use server::{ServerAuthMode, ServerStartSpec};
pub use server_session::{ServerClient, ServerConnect, ServerReadClient};
pub use snapshot::{SnapshotCreateOptions, VerifyOptions, snapshot_create_argv};
pub use stdin::{
    DEFAULT_STDIN_FINALIZE_TIMEOUT, STDIN_FINALIZE_GRACE, StdinOutcome, StdinSnapshot, StdinWriter,
};

use process::Runner;

/// Environment variables for the kopia process. Prints the names only: the values
/// include the repository password and the storage credentials.
#[derive(Clone, Default)]
struct EnvVars(BTreeMap<String, String>);

impl fmt::Debug for EnvVars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = self.0.keys().map(|name| (name, format_args!("***")));
        f.debug_map().entries(redacted).finish()
    }
}

/// Builder for [`KopiaClient`].
#[derive(Debug, Clone, Default)]
pub struct KopiaClientBuilder {
    binary: Option<PathBuf>,
    common_env: EnvVars,
    common_env_remove: BTreeSet<String>,
    common_args: Vec<String>,
    default_timeout: Option<Duration>,
}

impl KopiaClientBuilder {
    /// Set the path to the kopia binary. Injectable so tests can point at a
    /// fake shim. Defaults to `kopia` (resolved via `PATH`).
    pub fn binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = Some(binary.into());
        self
    }

    /// Add an environment variable applied to every invocation. Use this for
    /// `KOPIA_PASSWORD`, `KOPIA_CONFIG_PATH`, cache dirs, and S3 credentials.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.common_env.0.insert(key.into(), value.into());
        self
    }

    /// Record an environment variable to UNSET on every spawned command
    /// (`Command::env_remove`), mirroring the `None` half of the
    /// per-invocation overlay semantics (see `run_with_env`: `Some(v)` sets,
    /// `None` unsets). Use this to keep an ambient/inherited credential from
    /// leaking into a client that must not see it (e.g. the source
    /// `KOPIA_PASSWORD` on a destination-configured replication client).
    /// Applied AFTER [`Self::env`], so a key both set and removed ends up
    /// unset; a later per-invocation overlay `Some(v)` still wins.
    pub fn env_remove(mut self, key: impl Into<String>) -> Self {
        self.common_env_remove.insert(key.into());
        self
    }

    /// Add a global arg applied (after the subcommand tokens) to every
    /// invocation. Must be a flag kopia accepts on *every* subcommand (e.g. a
    /// global flag); per-subcommand flags belong on the specific method.
    /// Prefer env vars for cross-cutting behavior.
    pub fn common_arg(mut self, arg: impl Into<String>) -> Self {
        self.common_args.push(arg.into());
        self
    }

    /// Default per-invocation timeout. `None` means no timeout.
    pub fn default_timeout(mut self, timeout: Duration) -> Self {
        self.default_timeout = Some(timeout);
        self
    }

    /// Finalize, applying the client policy every [`KopiaClient`] carries:
    /// - `--no-auto-maintenance`, unconditionally. kopia's hidden default-on
    ///   `--auto-maintenance` runs maintenance as a side effect of other commands
    ///   (even `policy set`, verified on 0.23.1) when the client identity is the
    ///   maintenance owner; only the Maintenance CR's `maintenance run` may.
    /// - [`crate::env::CHECK_FOR_UPDATES_ENV`]`=false` (no client phones GitHub)
    ///   unless the caller set or removed it explicitly.
    pub fn build(self) -> KopiaClient {
        let mut common_args = self.common_args;
        common_args.push("--no-auto-maintenance".into());
        let mut common_env = self.common_env;
        if !self
            .common_env_remove
            .contains(crate::env::CHECK_FOR_UPDATES_ENV)
        {
            common_env
                .0
                .entry(crate::env::CHECK_FOR_UPDATES_ENV.to_string())
                .or_insert_with(|| "false".to_string());
        }
        KopiaClient {
            runner: Runner {
                binary: self.binary.unwrap_or_else(|| PathBuf::from("kopia")),
                common_env,
                common_env_remove: self.common_env_remove,
                common_args,
                default_timeout: self.default_timeout,
                endpoint: Endpoint::Storage,
            },
        }
    }
}

/// A kopia client backed by the real `kopia` binary via `tokio::process`, not yet
/// connected to a repository.
///
/// All it can do is connect ([`Self::repository_connect`],
/// [`Self::repository_connect_readonly`], [`Self::repository_connect_server`],
/// [`Self::repository_connect_server_readonly`]) or create
/// ([`Self::repository_create`]). Each returns the session whose verbs that connection
/// supports, so no verb can run before a connect succeeded.
///
/// The connection itself lives in the kopia config file the environment names. Two
/// repositories open at once therefore need two clients with different
/// [`crate::env::CONFIG_PATH_ENV`], and reconnecting one client replaces the
/// connection behind the sessions it handed out before.
///
/// Construction is pure — building a client never spawns a process. Only the
/// `async` methods invoke `kopia`. The builder defaults the binary to `kopia`
/// (resolved via `PATH`); inject a path for tests or non-standard images:
///
/// ```
/// use std::path::PathBuf;
/// use kopiur_kopia::KopiaClient;
///
/// let client = KopiaClient::builder().build();
/// assert_eq!(client.binary(), &PathBuf::from("kopia"));
///
/// let custom = KopiaClient::builder()
///     .binary("/usr/local/bin/kopia")
///     .env("KOPIA_PASSWORD", "s3cr3t")
///     .build();
/// assert_eq!(custom.binary(), &PathBuf::from("/usr/local/bin/kopia"));
/// ```
#[derive(Debug, Clone)]
pub struct KopiaClient {
    runner: Runner,
}

/// The raw outcome of running a kopia subprocess.
struct RawOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl KopiaClient {
    /// Start building a client.
    pub fn builder() -> KopiaClientBuilder {
        KopiaClientBuilder::default()
    }

    /// The configured binary path (useful for diagnostics / tests).
    pub fn binary(&self) -> &PathBuf {
        &self.runner.binary
    }

    /// The environment applied to every invocation (useful for tests asserting
    /// that the cache/log/config dirs were injected).
    pub fn common_env(&self) -> &BTreeMap<String, String> {
        &self.runner.common_env.0
    }

    /// The environment-variable names UNSET on every invocation (useful for
    /// tests asserting a credential is structurally kept away from a client).
    pub fn common_env_remove(&self) -> &BTreeSet<String> {
        &self.runner.common_env_remove
    }

    /// The global args appended after the subcommand on every invocation
    /// (useful for tests asserting e.g. `--no-auto-maintenance` is always
    /// present).
    pub fn common_args(&self) -> &[String] {
        &self.runner.common_args
    }

    /// The timeout applied to every invocation when set (useful for tests
    /// asserting a caller time-bounds its subprocesses).
    pub fn default_timeout(&self) -> Option<Duration> {
        self.runner.default_timeout
    }
}

/// Push a kingpin `--[no-]flag` boolean tri-state (`Some(true)` → `--flag`,
/// `Some(false)` → `--no-flag`). This is `kopia snapshot restore`'s flag
/// grammar (`--[no-]overwrite-files`, …) — NOT `policy set`'s (see
/// [`push_valued_tristate`]); the two commands genuinely differ.
fn push_tristate(args: &mut Vec<String>, flag: &str, value: Option<bool>) {
    match value {
        Some(true) => args.push(format!("--{flag}")),
        Some(false) => args.push(format!("--no-{flag}")),
        None => {}
    }
}

#[cfg(test)]
mod tests;
