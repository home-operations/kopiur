//! Replication verbs: blob-level `kopia repository sync-to` and snapshot-level
//! `kopia snapshot migrate`, with their option types and pure argv builders.

use std::collections::{BTreeMap, BTreeSet};

use super::arg::plain;
use super::connected::{Route, WriteSession};
use super::output::{StderrLog, is_problem_line};
use super::{ConnectSpec, DirectReadClient, push_tristate};
use crate::error::KopiaError;

/// Which source-repository snapshot sources `kopia snapshot migrate` copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrateSources {
    /// `--all`: migrate every source present in the source repository.
    All,
    /// One `--sources <spec>` per entry. Each spec is a kopia source triple
    /// rendered as `username@hostname:/path` (see
    /// [`crate::model::SnapshotSource::identity`]).
    List(Vec<String>),
}

/// Options for `kopia snapshot migrate --source-config <path>` — logical
/// (snapshot-level) replication from another repository into the CONNECTED
/// one. See [`WriteSession::snapshot_migrate`] for the execution contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMigrateOptions {
    /// `--source-config`: path to the kopia config file of the SOURCE
    /// repository. The source password is read from that config's persisted
    /// credentials (`<config>.kopia-password` — see
    /// [`ConnectOptions::persist_credentials`](super::ConnectOptions::persist_credentials)), never from this client's
    /// `KOPIA_PASSWORD` (which belongs to the connected destination).
    pub source_config_path: String,
    /// Which sources to migrate.
    pub sources: MigrateSources,
    /// `--latest-only`: migrate only the latest snapshot per source.
    pub latest_only: bool,
    /// `--parallel <n>`: how many sources to migrate concurrently.
    pub parallel: Option<u32>,
}

/// What a `kopia snapshot migrate` that exited 0 reported on stderr.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrateReport {
    /// The distinct problem lines. Sorted, because kopia works in parallel and
    /// prints them in a different order each time, while a status message built
    /// from them has to be the same for the same failure.
    pub problems: BTreeSet<String>,
}

impl MigrateReport {
    fn from_stderr(stderr: &str) -> Self {
        Self {
            problems: stderr
                .lines()
                .map(str::trim)
                .filter(|l| is_problem_line(l))
                .map(str::to_string)
                .collect(),
        }
    }
}

/// Options for `kopia repository sync-to` (ADR-0005 §13(d) / issue #216). Every
/// field's `None`/`false` reproduces kopia's own default — an all-`None`,
/// `delete_extra: false` instance yields the exact same argv `sync_to_args`
/// produced before this struct existed. The tri-state booleans map to kopia's
/// `--[no-]flag` grammar, same as [`RestoreOptions`](super::RestoreOptions): `Some(true)` → `--flag`,
/// `Some(false)` → `--no-flag`, `None` → omit (kopia default).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncToOptions {
    /// `--parallel`: copy parallelism to the destination (kopia default `1` —
    /// sequential; the root cause of #216's multi-week initial-seed times).
    pub parallel: Option<u32>,
    /// `--delete`: prune destination-only blobs for a true mirror (kopia
    /// default `false` — additive sync, never removes destination content).
    pub delete_extra: bool,
    /// `--[no-]must-exist`: fail instead of initializing the destination's
    /// repository-format blob (kopia default `false`).
    pub must_exist: Option<bool>,
    /// `--[no-]times`: synchronize blob modification times to the destination,
    /// when supported (kopia default `true`).
    pub times: Option<bool>,
    /// `--[no-]update`: update blobs already present at the destination when
    /// the source copy is newer (kopia default `true`).
    pub update: Option<bool>,
    /// `--max-download-speed`: cap read throughput from the source, bytes/sec
    /// (kopia default: unlimited).
    pub max_download_speed_bytes_per_second: Option<i64>,
    /// `--max-upload-speed`: cap write throughput to the destination, bytes/sec
    /// (kopia default: unlimited).
    pub max_upload_speed_bytes_per_second: Option<i64>,
}

/// Mirroring only READS the connected repository, so a read session is enough. The
/// destination is written with its own credentials and is never connected.
impl DirectReadClient {
    /// Mirror the *connected* repository's blobs to a destination backend
    /// (`kopia repository sync-to <destination> [flags]`), ADR-0005 §13(d) / issue
    /// #216. The caller must already be connected to the **source** repository;
    /// this copies its blobs to `destination`. The destination's backend args are
    /// built by `ConnectSpec::backend_args` (the same builder connect/create use),
    /// so a new backend variant is wired through automatically. `opts` carries the
    /// tuning knobs (parallelism, `--delete`, the must-exist/times/update
    /// tri-states, throughput caps) — see [`SyncToOptions`]. Destination
    /// credentials are supplied via the environment, never on argv, exactly like
    /// connect/create. Success is exit code 0.
    pub async fn repository_sync_to(
        &self,
        destination: &ConnectSpec,
        opts: &SyncToOptions,
    ) -> Result<(), KopiaError> {
        self.repository_sync_to_with_env(destination, opts, &BTreeMap::new())
            .await
    }

    /// [`Self::repository_sync_to`] with a per-invocation environment overlay
    /// applied to the `sync-to` subprocess only. The replication mover uses this to
    /// give the **destination** backend its own credentials: it maps each of the
    /// destination backend's env-delivered credential vars (`AWS_*`, `AZURE_*`, …)
    /// from the `KOPIUR_DEST_`-prefixed copy in its environment, and unsets any that
    /// the destination doesn't provide so a source credential cannot leak. The
    /// *source* repository is read from the persisted connection config (kopia bakes
    /// the source storage credentials in at `repository connect`), so overlaying the
    /// plain credential names here cannot disturb the source read. `Some(v)` sets a
    /// var, `None` removes it. Credentials travel via env, never argv.
    pub async fn repository_sync_to_with_env(
        &self,
        destination: &ConnectSpec,
        opts: &SyncToOptions,
        dest_env: &BTreeMap<String, Option<String>>,
    ) -> Result<(), KopiaError> {
        let args = sync_to_args(destination, opts);
        self.runner()
            .run_ok_with_env(&args, dest_env)
            .await
            .map(|_| ())
    }
}

impl<R: Route> WriteSession<R> {
    /// Copy snapshot manifests (and their content) from ANOTHER repository
    /// into the CONNECTED one (`kopia snapshot migrate --source-config
    /// <path>`). The caller must already be connected to the **destination**;
    /// the source repository is opened from the config file named in
    /// [`SnapshotMigrateOptions::source_config_path`], authenticating with
    /// that config's PERSISTED password (see
    /// [`ConnectOptions::persist_credentials`](super::ConnectOptions::persist_credentials)) — this client's
    /// `KOPIA_PASSWORD` belongs to the destination. `snapshot migrate` has no
    /// `--json`; success is exit code 0, like
    /// [`DirectReadClient::repository_sync_to`].
    ///
    /// **CAVEAT — kopia exits 0 even when a per-source migration failed**: the
    /// per-source migration goroutines only LOG their errors (verified against
    /// kopia 0.23.1's `cli/command_snapshot_migrate.go`), so a zero exit does
    /// NOT mean every selected snapshot arrived. Callers MUST post-verify by
    /// listing the destination
    /// ([`ReadSession::snapshot_list_all`](crate::ReadSession::snapshot_list_all)) and
    /// checking that every expected `(identity, startTime)` pair is present. The problems
    /// kopia did report are logged at warn as they arrive and returned in the
    /// [`MigrateReport`] (#934).
    ///
    /// **The destination's own kopia retention runs during a migrate**: every
    /// upload checkpoint (45 minutes in) applies the retention policy in effect
    /// for that source, deleting copies outside it (#935). Callers MUST pin
    /// retention on the destination first.
    pub async fn snapshot_migrate(
        &self,
        opts: &SnapshotMigrateOptions,
    ) -> Result<MigrateReport, KopiaError> {
        let args = plain(&snapshot_migrate_args(opts));
        let out = self
            .runner()
            .run_logged(&args, &BTreeMap::new(), StderrLog::SurfaceProblems)
            .await?;
        if out.code == Some(0) {
            Ok(MigrateReport::from_stderr(&out.stderr))
        } else {
            Err(self.runner().non_zero_exit(&args, out.code, &out.stderr))
        }
    }
}

/// Build the args for `kopia snapshot migrate` plus options. Pure so it is
/// unit-testable without spawning kopia. Exact shape: `["snapshot", "migrate",
/// "--source-config", <path>]`, then `--all` OR one `--sources <spec>` per
/// list entry, then `--latest-only` when set, `--parallel <n>` when set, then
/// always an explicit `--no-policies`. kopia's own default is to import the
/// source's policies, and it does so inside the migrate, where an imported
/// retention takes effect before anyone can override it (#935). A caller that
/// wants policies copied does it beforehand
/// ([`KopiaClient::policy_export`]/[`KopiaClient::policy_import`]).
pub(super) fn snapshot_migrate_args(opts: &SnapshotMigrateOptions) -> Vec<String> {
    let mut args = vec![
        "snapshot".into(),
        "migrate".into(),
        "--source-config".into(),
        opts.source_config_path.clone(),
    ];
    match &opts.sources {
        MigrateSources::All => args.push("--all".into()),
        MigrateSources::List(specs) => {
            for spec in specs {
                args.push("--sources".into());
                args.push(spec.clone());
            }
        }
    }
    if opts.latest_only {
        args.push("--latest-only".into());
    }
    if let Some(p) = opts.parallel {
        args.push("--parallel".into());
        args.push(p.to_string());
    }
    args.push("--no-policies".into());
    args
}

/// Build the args for `kopia repository sync-to <destination> [flags]`. Pure so it
/// is unit-testable without spawning kopia (ADR-0005 §13(d) / issue #216). The
/// destination's backend selection reuses `ConnectSpec::backend_args`, so every
/// backend is wired through. `--must-exist`/`--times`/`--update` are kopia
/// (kingpin) BOOLEAN flags: `--must-exist=false` is a parse error (`unexpected
/// false`) — but the `--no-must-exist`/`--no-times`/`--no-update` negated forms
/// ARE accepted (smoke-tested against kopia 0.23.1), so [`push_tristate`] is used
/// for all three exactly like `snapshot restore`'s tri-states. `None` on any
/// field omits its flag entirely, leaving kopia's own default in effect.
pub(super) fn sync_to_args(destination: &ConnectSpec, opts: &SyncToOptions) -> Vec<String> {
    let mut args = vec!["repository".into(), "sync-to".into()];
    args.extend(destination.backend_args());
    if let Some(p) = opts.parallel {
        args.push("--parallel".into());
        args.push(p.to_string());
    }
    if opts.delete_extra {
        args.push("--delete".into());
    }
    push_tristate(&mut args, "must-exist", opts.must_exist);
    push_tristate(&mut args, "times", opts.times);
    push_tristate(&mut args, "update", opts.update);
    if let Some(s) = opts.max_download_speed_bytes_per_second {
        args.push("--max-download-speed".into());
        args.push(s.to_string());
    }
    if let Some(s) = opts.max_upload_speed_bytes_per_second {
        args.push("--max-upload-speed".into());
        args.push(s.to_string());
    }
    args
}
