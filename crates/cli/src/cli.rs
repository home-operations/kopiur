//! The clap command tree. Parsing only — every command's behavior lives in
//! `crate::cmd`, taking the parsed args as input, so the flag→action mapping
//! is unit-testable without a cluster.

use std::path::PathBuf;

use kopiur_api::common::{FailurePolicy, ObjectRef, RepositoryRef};
use kopiur_api::restore::{
    FromPolicy, IdentitySource, PathSelection, PvcTemplate, RestoreOptions, RestorePolicy,
};
use kopiur_api::{PopulatorTarget, RestoreSource, RestoreTarget};
use kopiur_ops::actions::restore::RestoreRequest;
use kopiur_ops::actions::snapshot::SnapshotNowRequest;

use crate::error::CliError;
use crate::output::OutputFormat;

/// `kubectl kopiur` — operate the kopiur backup operator from the command line.
#[derive(clap::Parser, Debug)]
#[command(
    name = "kubectl-kopiur",
    bin_name = "kubectl kopiur",
    version = crate::consts::VERSION,
    about = "Operate kopiur: trigger and inspect backups, suspend/resume resources",
    propagate_version = true
)]
pub struct Cli {
    /// Flags shared by every subcommand (kubeconfig, namespace, output, …).
    #[command(flatten)]
    pub global: GlobalArgs,
    /// The action to perform.
    #[command(subcommand)]
    pub command: Command,
}

/// Connection/scope/output flags shared by every subcommand, mirroring
/// kubectl's of the same name.
#[derive(clap::Args, Debug)]
pub struct GlobalArgs {
    /// Path to the kubeconfig file to use (default: $KUBECONFIG, then
    /// ~/.kube/config, then in-cluster).
    #[arg(long, global = true, value_name = "PATH")]
    pub kubeconfig: Option<PathBuf>,

    /// Kubeconfig context to use (default: the current context).
    #[arg(long, global = true, value_name = "NAME")]
    pub context: Option<String>,

    /// Namespace to operate in (default: the kubeconfig context's namespace).
    #[arg(
        short = 'n',
        long,
        global = true,
        value_name = "NS",
        conflicts_with = "all_namespaces"
    )]
    pub namespace: Option<String>,

    /// List across all namespaces.
    #[arg(short = 'A', long, global = true)]
    pub all_namespaces: bool,

    /// Output format.
    #[arg(short = 'o', long, global = true, value_enum, default_value_t)]
    pub output: OutputFormat,

    /// Verbose diagnostics on stderr (-v: debug, -vv: trace). The KOPIUR_LOG
    /// env var accepts a full tracing filter expression instead.
    #[arg(short = 'v', long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,
}

/// Top-level subcommands.
#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Trigger a backup run.
    #[command(subcommand)]
    Snapshot(SnapshotCommand),
    /// Restore a snapshot into a PVC (or stage a populator source).
    Restore(Box<RestoreArgs>),
    /// Pause reconciliation of a kopiur resource (sets its suspend field).
    Suspend(SuspendArgs),
    /// Resume a previously suspended kopiur resource.
    Resume(SuspendArgs),
    /// Inspect Snapshot objects.
    #[command(subcommand)]
    Snapshots(SnapshotsCommand),
    /// Stream a mover Job's logs for a Snapshot or Restore.
    #[command(subcommand)]
    Logs(LogsCommand),
    /// Run repository maintenance now.
    #[command(subcommand)]
    Maintenance(MaintenanceCommand),
    /// Run a replication now.
    #[command(subcommand)]
    Replication(ReplicationCommand),
    /// Translate other tools' backup configs into kopiur objects.
    #[command(subcommand)]
    Migrate(MigrateCommand),
    /// One-screen health overview: repositories, policies, schedules, in-flight work.
    Status(StatusArgs),
    /// Diagnose a kopiur installation: CRDs, operator, webhook, repositories,
    /// credentials, stuck work. Exit 1 if anything failed a check.
    Doctor(DoctorArgs),
    /// List files in a snapshot (read-only, via a warm in-cluster session pod).
    Ls(LsArgs),
    /// Print one file from a snapshot to stdout (read-only).
    Cat(CatArgs),
    /// Download one file from a snapshot to a local path (read-only).
    Download(DownloadArgs),
    /// Interactively browse a snapshot's files (ls/cd/cat/get REPL, read-only).
    Browse(BrowseArgs),
    /// Manage browse session pods.
    #[command(subcommand)]
    Session(SessionCommand),
}

/// Flags shared by every snapshot-browsing command (`ls`/`cat`/`download`/
/// `browse`): which Snapshot to read and which transport to read it through.
#[derive(clap::Args, Debug)]
pub struct BrowseCommonArgs {
    /// The Snapshot object whose kopia snapshot to read.
    #[arg(value_name = "SNAPSHOT")]
    pub snapshot: String,

    /// How long the in-cluster session pod stays warm after connecting
    /// (e.g. 5m, 1h; default 15m). Repeated commands reuse the warm session.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub session_ttl: Option<std::time::Duration>,

    /// Read with a local kopia binary instead of an in-cluster session pod.
    /// Needs `get secrets` RBAC and a backend reachable from this machine.
    #[arg(long)]
    pub local: bool,

    /// Path to the local kopia binary (with --local; default: the
    /// KOPIUR_KOPIA_BINARY env var, then `kopia` on PATH).
    #[arg(long, value_name = "PATH", requires = "local")]
    pub kopia_bin: Option<PathBuf>,
}

impl BrowseCommonArgs {
    /// The effective session TTL: the flag, or the 15-minute default shared
    /// with the mover's `BrowseSessionOp` wire default.
    pub fn ttl(&self) -> std::time::Duration {
        self.session_ttl
            .unwrap_or(std::time::Duration::from_secs(900))
    }
}

/// Flags for `ls`.
#[derive(clap::Args, Debug)]
pub struct LsArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// Directory to list, relative to the snapshot root (default: the root).
    #[arg(value_name = "PATH")]
    pub path: Option<String>,
}

/// Flags for `cat`.
#[derive(clap::Args, Debug)]
pub struct CatArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// File to print, relative to the snapshot root.
    #[arg(value_name = "PATH")]
    pub path: String,
}

/// Flags for `download`.
#[derive(clap::Args, Debug)]
pub struct DownloadArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// File to download, relative to the snapshot root.
    #[arg(value_name = "PATH")]
    pub path: String,
    /// Local destination (default: the file's own name in the current directory).
    #[arg(value_name = "DEST")]
    pub dest: Option<PathBuf>,
}

/// Flags for `browse`.
#[derive(clap::Args, Debug)]
pub struct BrowseArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// Keep the session pod warm on exit (default: end it). A kept session
    /// expires after its TTL, or end it with `kubectl kopiur session end`.
    #[arg(long)]
    pub keep: bool,
}

/// `kubectl kopiur session …`
#[derive(clap::Subcommand, Debug)]
pub enum SessionCommand {
    /// End a repository's warm browse session (deletes its Job).
    End(SessionEndArgs),
}

/// Flags for `session end`: name a Snapshot (the session of its repository is
/// ended) or the repository directly.
#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("which").required(true)))]
pub struct SessionEndArgs {
    /// End the session of the repository this Snapshot lives in.
    #[arg(value_name = "SNAPSHOT", group = "which")]
    pub snapshot: Option<String>,

    /// End the session of this Repository/ClusterRepository directly.
    #[arg(long, value_name = "NAME", group = "which")]
    pub repository: Option<String>,

    /// Which repository kind --repository names.
    #[arg(
        long,
        value_enum,
        default_value_t,
        value_name = "KIND",
        requires = "repository"
    )]
    pub repository_kind: RepositoryKindArg,
}

/// `kubectl kopiur maintenance …`
#[derive(clap::Subcommand, Debug)]
pub enum MaintenanceCommand {
    /// Run maintenance now, outside its schedule.
    Run(MaintenanceRunArgs),
}

/// Flags for `maintenance run`: name the Maintenance CR, or find it via the
/// repository it covers.
#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("which").required(true)))]
pub struct MaintenanceRunArgs {
    /// The Maintenance object to run.
    #[arg(value_name = "NAME", group = "which")]
    pub name: Option<String>,

    /// Find the Maintenance for this Repository/ClusterRepository.
    #[arg(long, value_name = "NAME", group = "which")]
    pub repository: Option<String>,

    /// Which repository kind --repository names.
    #[arg(
        long,
        value_enum,
        default_value_t,
        value_name = "KIND",
        requires = "repository"
    )]
    pub repository_kind: RepositoryKindArg,

    /// Run full maintenance (compaction and space reclaim) instead of quick.
    #[arg(long)]
    pub full: bool,

    /// Wait for the run to finish: exit 0 on success, 1 on failure.
    #[arg(long)]
    pub wait: bool,

    /// Give up waiting after this long (e.g. 90s, 30m, 1h; default 30m).
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<std::time::Duration>,
}

/// `kubectl kopiur replication …`
#[derive(clap::Subcommand, Debug)]
pub enum ReplicationCommand {
    /// Run a replication now, outside its schedule.
    Run(ReplicationRunArgs),
}

/// `--kind` values; mirrors [`kopiur_ops::replication::ReplicationKind`], which
/// the dispatch `match`es exhaustively. Closed enum: a future replication kind
/// cannot compile until the conversion below names it too.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplicationKindArg {
    /// RepositoryReplication — blob mirror (`kopia repository sync-to`).
    #[value(alias = "repo", alias = "repositoryreplication")]
    Repository,
    /// SnapshotReplication — logical copy (`kopia snapshot migrate`).
    #[value(alias = "snap", alias = "snapshotreplication")]
    Snapshot,
}

impl From<ReplicationKindArg> for kopiur_ops::replication::ReplicationKind {
    fn from(value: ReplicationKindArg) -> Self {
        match value {
            ReplicationKindArg::Repository => Self::RepositoryReplication,
            ReplicationKindArg::Snapshot => Self::SnapshotReplication,
        }
    }
}

/// Flags for `replication run`.
#[derive(clap::Args, Debug)]
pub struct ReplicationRunArgs {
    /// The replication object to run.
    #[arg(value_name = "NAME")]
    pub name: String,

    /// Which replication kind NAME is. Omit to detect it (works when only one
    /// kind has that name).
    #[arg(long, value_enum, value_name = "KIND")]
    pub kind: Option<ReplicationKindArg>,

    /// Wait for the run to finish: exit 0 on success, 1 on failure.
    #[arg(long)]
    pub wait: bool,

    /// Give up waiting after this long (e.g. 90s, 30m, 1h; default 30m).
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<std::time::Duration>,
}

/// `kubectl kopiur migrate …`
#[derive(clap::Subcommand, Debug)]
pub enum MigrateCommand {
    /// Translate VolSync ReplicationSources/Destinations into kopiur
    /// SnapshotPolicy/SnapshotSchedule/Restore manifests. restic sources move
    /// config only (the kopiur repository starts empty); kopia sources
    /// (perfectra1n/volsync fork) reuse the existing repository and its snapshots.
    Volsync(MigrateVolsyncArgs),
}

/// Flags for `migrate volsync`.
#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("repo_source").required(true)))]
pub struct MigrateVolsyncArgs {
    /// Translate only this ReplicationSource (default: all in the namespace).
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// Point the translated policies at this existing kopiur repository.
    #[arg(long, value_name = "NAME", group = "repo_source")]
    pub repository: Option<String>,

    /// Which repository kind --repository names.
    #[arg(
        long,
        value_enum,
        default_value_t,
        value_name = "KIND",
        requires = "repository"
    )]
    pub repository_kind: RepositoryKindArg,

    /// Read each repository Secret and emit a kopiur Repository from it.
    /// restic: also emits credential Secrets with a REPLACE_ME kopia password
    /// you must set. kopia (fork): reuses the existing repository and Secret.
    #[arg(long, group = "repo_source")]
    pub resolve_secrets: bool,

    /// Also translate ReplicationDestinations into deploy-or-restore Restores.
    #[arg(long)]
    pub include_destinations: bool,

    /// Exit 1 without output if any field cannot be translated. Not allowed
    /// with --resolve-secrets.
    #[arg(long, conflicts_with = "resolve_secrets")]
    pub strict: bool,

    /// Apply the translated objects (refused while any REPLACE_ME remains).
    #[arg(long)]
    pub apply: bool,

    // --- offline / GitOps mode ---
    /// Read VolSync objects from these YAML files, directories, or `-` (stdin)
    /// instead of the cluster. Repeatable; no kubeconfig needed.
    #[arg(short = 'f', long = "filename", value_name = "PATH")]
    pub filename: Vec<PathBuf>,

    /// Read repository Secrets from these plaintext Secret YAML files,
    /// directories, or `-`. Repeatable. Use with --resolve-secrets and -f.
    #[arg(long, value_name = "PATH", requires = "resolve_secrets")]
    pub secrets: Vec<PathBuf>,

    /// With -f, still fetch referenced Secrets from the cluster (needs a
    /// kubeconfig). Alternative to --secrets.
    #[arg(long, requires = "resolve_secrets", conflicts_with = "secrets")]
    pub from_cluster_secrets: bool,

    /// Write one YAML file per ReplicationSource (plus _shared.yaml for derived
    /// Repositories/Secrets) into this directory instead of stdout.
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,

    /// Permit overwriting existing files in --out-dir.
    #[arg(long)]
    pub force: bool,
}

/// Flags for `status`.
#[derive(clap::Args, Debug)]
pub struct StatusArgs {
    /// Only this Repository/ClusterRepository (and the policies/schedules/work
    /// attached to it).
    #[arg(long, value_name = "NAME")]
    pub repository: Option<String>,

    /// Which repository kind --repository names.
    #[arg(
        long,
        value_enum,
        default_value_t,
        value_name = "KIND",
        requires = "repository"
    )]
    pub repository_kind: RepositoryKindArg,

    /// Namespace of the --repository, when it differs from the query scope
    /// (ignored for cluster-repository).
    #[arg(long, value_name = "NS", requires = "repository")]
    pub repository_namespace: Option<String>,
}

/// Flags for `doctor`.
#[derive(clap::Args, Debug)]
pub struct DoctorArgs {
    /// Treat a Snapshot/Restore Pending/Running longer than this as stuck.
    ///
    /// Objects blocked on something that needs a person (a missing Secret, a
    /// held mass-deletion breaker) are reported right away, whatever their age.
    #[arg(long, value_name = "DURATION", default_value = "1h", value_parser = parse_duration)]
    pub stuck_threshold: std::time::Duration,

    /// How far back a `Failed` Snapshot/Restore counts as a current problem
    /// (doctor fails). Older failures only warn.
    #[arg(long, value_name = "DURATION", default_value = "24h", value_parser = parse_duration)]
    pub failure_lookback: std::time::Duration,
}

/// Flags for `restore`: exactly one source, exactly one target (both enforced at
/// parse time).
///
/// The source flags cover `RestoreSource` completely. The target flags cover
/// three of `RestoreTarget`'s four variants — `streamExec` is manifest-only, and
/// `cmd::restore::restore_target_from_args` refuses with a message that says so
/// rather than pretending the mapping is total.
#[derive(clap::Args, Debug)]
#[command(
    group(clap::ArgGroup::new("source").required(true)),
    group(clap::ArgGroup::new("target").required(true))
)]
pub struct RestoreArgs {
    // --- source (exactly one) ---
    /// Restore from this Snapshot CR (scheduled, manual, or discovered).
    #[arg(long, value_name = "SNAPSHOT", group = "source")]
    pub from_snapshot: Option<String>,

    /// Restore the latest snapshot of this SnapshotPolicy (works even with no
    /// Snapshot CR present).
    #[arg(long, value_name = "POLICY", group = "source")]
    pub from_policy: Option<String>,

    /// Restore from a raw kopia identity (user@host[:path]), e.g. snapshots
    /// not written by kopiur. Requires --repository.
    #[arg(
        long,
        value_name = "USER@HOST[:PATH]",
        group = "source",
        value_parser = parse_identity,
        requires = "repository"
    )]
    pub identity: Option<IdentityArg>,

    /// Namespace of the --from-snapshot Snapshot (default: the restore's).
    #[arg(long, value_name = "NS", requires = "from_snapshot")]
    pub snapshot_namespace: Option<String>,

    /// Namespace of the --from-policy SnapshotPolicy (default: the restore's).
    #[arg(long, value_name = "NS", requires = "from_policy")]
    pub policy_namespace: Option<String>,

    /// Point-in-time: newest snapshot at or before this RFC3339 timestamp
    /// (--from-policy / --identity only).
    #[arg(long, value_name = "RFC3339", conflicts_with = "from_snapshot")]
    pub as_of: Option<String>,

    /// 0 = latest, 1 = previous, … (--from-policy / --identity only).
    #[arg(long, value_name = "N", conflicts_with = "from_snapshot")]
    pub offset: Option<i64>,

    /// The kopia source path to read (--from-policy only), e.g. /pvc/<member>.
    /// Needed to restore a pvcSelector member into a differently-named PVC or
    /// another namespace.
    // `requires` alone is satisfied by ANY member of the `source` group in clap
    // (`--from-snapshot … --source-path` parsed), so the other sources are
    // named as explicit conflicts too.
    #[arg(
        long,
        value_name = "KOPIA_PATH",
        requires = "from_policy",
        conflicts_with_all = ["from_snapshot", "identity"]
    )]
    pub source_path: Option<String>,

    /// Pin an exact kopia snapshot ID (--identity only; excludes --as-of/--offset).
    #[arg(
        long,
        value_name = "ID",
        requires = "identity",
        conflicts_with_all = ["as_of", "offset"]
    )]
    pub snapshot_id: Option<String>,

    // --- repository (required with --identity, optional override otherwise) ---
    /// The Repository/ClusterRepository holding the snapshot (required with
    /// --identity; otherwise derived from the source).
    #[arg(long, value_name = "NAME")]
    pub repository: Option<String>,

    /// Which repository kind --repository names.
    #[arg(
        long,
        value_enum,
        default_value_t,
        value_name = "KIND",
        requires = "repository"
    )]
    pub repository_kind: RepositoryKindArg,

    /// Namespace of the --repository (ignored for cluster-repository).
    #[arg(long, value_name = "NS", requires = "repository")]
    pub repository_namespace: Option<String>,

    // --- target (exactly one) ---
    /// Write into this existing PVC.
    #[arg(long, value_name = "PVC", group = "target")]
    pub to_pvc: Option<String>,

    /// Have the operator create this PVC as the target. Requires --size.
    #[arg(long, value_name = "NAME", group = "target", requires = "size")]
    pub create_pvc: Option<String>,

    /// Populator mode: a PVC claims the restore later via `spec.dataSourceRef`.
    #[arg(long, group = "target")]
    pub populator: bool,

    /// Requested size of the created PVC (e.g. 10Gi).
    #[arg(long, value_name = "SIZE", requires = "create_pvc")]
    pub size: Option<String>,

    /// StorageClass of the created PVC (default: the cluster default).
    #[arg(long, value_name = "CLASS", requires = "create_pvc")]
    pub storage_class: Option<String>,

    /// Access mode of the created PVC, repeatable (e.g. ReadWriteOnce).
    #[arg(
        long = "access-mode",
        value_name = "MODE",
        requires = "create_pvc",
        value_parser = parse_access_mode
    )]
    pub access_modes: Vec<kopiur_api::common::PvcAccessMode>,

    // --- partial restore ---
    /// Restore only this path out of the snapshot (a file or a directory,
    /// relative to the snapshot root, e.g. `docs/report.odt`), to the same
    /// relative location in the target; repeatable. Sibling files in the target
    /// are left untouched. Default: restore everything.
    #[arg(long = "path", value_name = "PATH")]
    pub paths: Vec<String>,

    // --- kopia restore options ---
    /// Delete files in the target that are not in the snapshot (exact mirror;
    /// default is additive restore). With `--path`, scoped to each selected
    /// directory.
    #[arg(long)]
    pub enable_file_deletion: bool,

    /// Whether permission errors are tolerated (operator default: true).
    #[arg(long, value_name = "BOOL")]
    pub ignore_permission_errors: Option<bool>,

    /// Whether files are written atomically (operator default: true).
    #[arg(long, value_name = "BOOL")]
    pub write_files_atomically: Option<bool>,

    /// Restore parallelism (kopia default: 8; 1 disables parallelism).
    #[arg(long, value_name = "N")]
    pub parallel: Option<u32>,

    /// Whether restored files are written sparsely (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub write_sparse_files: Option<bool>,

    /// Whether file owners are skipped during restore (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_owners: Option<bool>,

    /// Whether file permissions are skipped during restore (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_permissions: Option<bool>,

    /// Whether file times are skipped during restore (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_times: Option<bool>,

    /// Whether existing files in the target are overwritten (kopia default: true).
    #[arg(long, value_name = "BOOL")]
    pub overwrite_files: Option<bool>,

    /// Whether existing directories in the target are overwritten (kopia default: true).
    #[arg(long, value_name = "BOOL")]
    pub overwrite_directories: Option<bool>,

    /// Whether existing symlinks in the target are overwritten (kopia default: true).
    #[arg(long, value_name = "BOOL")]
    pub overwrite_symlinks: Option<bool>,

    /// Whether all restore errors are ignored (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub ignore_errors: Option<bool>,

    /// Whether files/symlinks already present in the target are skipped (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_existing: Option<bool>,

    // --- credential projection ---
    /// Copy the repository's credential Secret(s) into this restore's
    /// namespace. For a ClusterRepository, needs `credentialProjection.allowed`.
    #[arg(long)]
    pub credential_projection: bool,

    // --- missing-snapshot policy ---
    /// What to do when no snapshot matches (operator default: fail, except
    /// continue for --from-policy).
    #[arg(long, value_enum, value_name = "MODE")]
    pub on_missing_snapshot: Option<OnMissingSnapshotArg>,

    /// How long the operator waits for the source snapshot to appear (e.g. 5m).
    #[arg(long, value_name = "DURATION", value_parser = parse_go_duration_string)]
    pub wait_timeout: Option<String>,

    // --- mover Job limits ---
    /// Mover Job retry budget (Job backoffLimit).
    #[arg(long, value_name = "N")]
    pub backoff_limit: Option<i32>,

    /// Wall-clock cap on the run in seconds (Job activeDeadlineSeconds).
    #[arg(long, value_name = "SECS")]
    pub active_deadline_seconds: Option<i64>,

    /// Seconds a mover pod may fail to start (e.g. ImagePullBackOff) before
    /// the run fails (failurePolicy.podStartupDeadlineSeconds).
    #[arg(long, value_name = "SECS")]
    pub pod_startup_deadline_seconds: Option<i64>,

    // --- invocation ---
    /// Name for the created Restore (default: restore-<source>-<timestamp>).
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// Wait for the Restore to reach Completed (exit 0) or Failed (exit 1).
    #[arg(long)]
    pub wait: bool,

    /// Stream the mover's logs while waiting (implies --wait).
    #[arg(long)]
    pub logs: bool,

    /// Give up waiting after this long (e.g. 90s, 30m, 1h; default 30m).
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<std::time::Duration>,
}

impl TryFrom<&RestoreArgs> for RestoreRequest {
    type Error = CliError;

    /// Fallible only through [`restore_target_from_args`]. The SOURCE arm stays
    /// total-by-parse: clap's `source` `ArgGroup` is `required(true)` and
    /// mutually exclusive, and every [`RestoreSource`] has a flag. The TARGET
    /// arm does not get that luxury — `RestoreTarget::StreamExec` (#451) has no
    /// flag, so the target mapping refuses by name instead of `unreachable!`.
    fn try_from(args: &RestoreArgs) -> Result<Self, Self::Error> {
        let source = match (&args.from_snapshot, &args.from_policy, &args.identity) {
            (Some(snapshot), None, None) => RestoreSource::SnapshotRef(ObjectRef {
                name: snapshot.clone(),
                namespace: args.snapshot_namespace.clone(),
            }),
            (None, Some(policy), None) => RestoreSource::FromPolicy(FromPolicy {
                name: policy.clone(),
                namespace: args.policy_namespace.clone(),
                as_of: args.as_of.clone(),
                offset: args.offset.unwrap_or(0),
                // The per-PVC path override (#443): `--source-path`, fromPolicy
                // only (clap rejects it beside any other source at parse time).
                source_path: args.source_path.clone(),
            }),
            (None, None, Some(identity)) => RestoreSource::Identity(IdentitySource {
                username: identity.username.clone(),
                hostname: identity.hostname.clone(),
                source_path: identity.source_path.clone(),
                snapshot_id: args.snapshot_id.clone(),
                as_of: args.as_of.clone(),
                offset: args.offset,
            }),
            _ => unreachable!("clap group enforces exactly one source"),
        };

        let target = restore_target_from_args(args)?;

        let repository = args.repository.as_ref().map(|name| RepositoryRef {
            kind: args.repository_kind.into(),
            name: name.clone(),
            namespace: args.repository_namespace.clone(),
        });

        let policy = if args.on_missing_snapshot.is_some() || args.wait_timeout.is_some() {
            Some(RestorePolicy {
                on_missing_snapshot: args.on_missing_snapshot.map(Into::into),
                wait_timeout: args.wait_timeout.clone(),
                // Repository-outage retry is set in the manifest, not by a flag.
                on_repository_unavailable: None,
                repository_retry: None,
            })
        } else {
            None
        };

        Ok(RestoreRequest {
            source,
            target,
            repository,
            options: restore_options_from_args(args),
            selection: (!args.paths.is_empty()).then(|| PathSelection {
                paths: args.paths.clone(),
            }),
            policy,
            credential_projection: args.credential_projection,
            failure_policy: failure_policy_from(
                args.backoff_limit,
                args.active_deadline_seconds,
                args.pod_startup_deadline_seconds,
            ),
            name: args.name.clone(),
        })
    }
}

/// **Pure.** Map the target flags onto exactly one [`RestoreTarget`].
///
/// Total, with no `_` arm and no `unreachable!`. clap's `target` ArgGroup is
/// `required(true)` and mutually exclusive, so the refusing arm should be dead —
/// but "should be" is not a type, and this is the CLI's user-facing entry point:
/// a regression in the group wiring would turn a mistyped flag into a panicked
/// binary with a backtrace instead of a sentence telling the user which flags
/// exist. The refusal also carries the one target the CLI genuinely cannot build,
/// `streamExec`, so a user looking for it is pointed at the manifest rather than
/// left to conclude the feature is missing.
///
/// [`RestoreTarget`] has a fourth variant this function never produces. That gap
/// is deliberate and pinned by `cli_builds_every_restore_target_it_supports`,
/// which matches the enum exhaustively — so a fifth variant has to decide whether
/// the CLI grows a flag for it or joins the manifest-only list.
fn restore_target_from_args(args: &RestoreArgs) -> Result<RestoreTarget, CliError> {
    match (&args.to_pvc, &args.create_pvc, args.populator) {
        (Some(existing), None, false) => Ok(RestoreTarget::PvcRef(ObjectRef {
            name: existing.clone(),
            namespace: None,
        })),
        (None, Some(create), false) => Ok(RestoreTarget::Pvc(PvcTemplate {
            name: create.clone(),
            storage_class_name: args.storage_class.clone(),
            capacity: args.size.clone(),
            access_modes: args.access_modes.clone(),
        })),
        (None, None, true) => Ok(RestoreTarget::Populator(PopulatorTarget {})),
        // Every remaining combination, spelled out rather than `_`: none given,
        // or more than one.
        (None, None, false)
        | (Some(_), Some(_), _)
        | (Some(_), None, true)
        | (None, Some(_), true) => Err(CliError::UnresolvedRestoreTarget {
            given: target_flags_given(args),
        }),
    }
}

/// The target flags actually present, for [`CliError::UnresolvedRestoreTarget`]'s
/// message. Pure; `none` rather than an empty list so the sentence still reads.
fn target_flags_given(args: &RestoreArgs) -> String {
    let given: Vec<&str> = [
        ("--to-pvc", args.to_pvc.is_some()),
        ("--create-pvc", args.create_pvc.is_some()),
        ("--populator", args.populator),
    ]
    .into_iter()
    .filter_map(|(flag, present)| present.then_some(flag))
    .collect();
    if given.is_empty() {
        "none".to_string()
    } else {
        given.join(", ")
    }
}

/// Build `spec.options` from the parsed flags, or `None` when nothing was set
/// (so a bare restore carries no optional noise on the wire). Split out of the
/// conversion so its 13-flag "is anything set" check doesn't compound that
/// function's cognitive complexity with the source/target dispatch.
fn restore_options_from_args(args: &RestoreArgs) -> Option<RestoreOptions> {
    let anything_set = args.enable_file_deletion
        || args.ignore_permission_errors.is_some()
        || args.write_files_atomically.is_some()
        || args.parallel.is_some()
        || args.write_sparse_files.is_some()
        || args.skip_owners.is_some()
        || args.skip_permissions.is_some()
        || args.skip_times.is_some()
        || args.overwrite_files.is_some()
        || args.overwrite_directories.is_some()
        || args.overwrite_symlinks.is_some()
        || args.ignore_errors.is_some()
        || args.skip_existing.is_some();
    anything_set.then_some(RestoreOptions {
        enable_file_deletion: args.enable_file_deletion,
        ignore_permission_errors: args.ignore_permission_errors,
        write_files_atomically: args.write_files_atomically,
        parallel: args.parallel,
        write_sparse_files: args.write_sparse_files,
        skip_owners: args.skip_owners,
        skip_permissions: args.skip_permissions,
        skip_times: args.skip_times,
        overwrite_files: args.overwrite_files,
        overwrite_directories: args.overwrite_directories,
        overwrite_symlinks: args.overwrite_symlinks,
        ignore_errors: args.ignore_errors,
        skip_existing: args.skip_existing,
    })
}

/// The mover-Job failure controls, or `None` when no flag set one (leaving the
/// operator's defaults). Shared by the `restore` and `snapshot now`
/// conversions, which take the identical three flags.
fn failure_policy_from(
    backoff_limit: Option<i32>,
    active_deadline_seconds: Option<i64>,
    pod_startup_deadline_seconds: Option<i64>,
) -> Option<FailurePolicy> {
    if backoff_limit.is_none()
        && active_deadline_seconds.is_none()
        && pod_startup_deadline_seconds.is_none()
    {
        return None;
    }
    Some(FailurePolicy {
        backoff_limit,
        active_deadline_seconds,
        pod_startup_deadline_seconds,
    })
}

/// A parsed `--identity user@host[:path]` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityArg {
    /// The kopia username.
    pub username: String,
    /// The kopia hostname.
    pub hostname: String,
    /// The kopia source path; absent matches any path for the identity.
    pub source_path: Option<String>,
}

/// Parse `user@host[:path]` into an [`IdentityArg`].
fn parse_identity(s: &str) -> Result<IdentityArg, String> {
    let (username, rest) = s
        .split_once('@')
        .ok_or_else(|| format!("expected USER@HOST[:PATH], got {s:?}"))?;
    if username.is_empty() {
        return Err(format!("empty username in {s:?}"));
    }
    let (hostname, source_path) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p.to_string())),
        None => (rest, None),
    };
    if hostname.is_empty() {
        return Err(format!("empty hostname in {s:?}"));
    }
    if let Some(p) = &source_path
        && p.is_empty()
    {
        return Err(format!("empty path after ':' in {s:?}"));
    }
    Ok(IdentityArg {
        username: username.to_string(),
        hostname: hostname.to_string(),
        source_path,
    })
}

/// Validate a Go-style duration (`90s`, `5m`, `1h`) but keep the original
/// string — `spec.policy.waitTimeout` carries it verbatim.
fn parse_go_duration_string(s: &str) -> Result<String, String> {
    kopiur_api::parse_go_duration(s)
        .map(|_| s.to_string())
        .ok_or_else(|| format!("expected a duration like 90s, 5m or 1h, got {s:?}"))
}

/// `--on-missing-snapshot` values; mirrors `kopiur_api::OnMissingSnapshot`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnMissingSnapshotArg {
    /// Fail the restore when no snapshot matches (fail-closed).
    Fail,
    /// Proceed without restoring (deploy-or-restore).
    Continue,
}

impl From<OnMissingSnapshotArg> for kopiur_api::OnMissingSnapshot {
    fn from(value: OnMissingSnapshotArg) -> Self {
        match value {
            OnMissingSnapshotArg::Fail => Self::Fail,
            OnMissingSnapshotArg::Continue => Self::Continue,
        }
    }
}

/// `kubectl kopiur snapshot …`
#[derive(clap::Subcommand, Debug)]
pub enum SnapshotCommand {
    /// Run a SnapshotPolicy now: create a manual Snapshot and (optionally)
    /// wait for it to finish.
    Now(SnapshotNowArgs),
}

/// Flags for `snapshot now`.
#[derive(clap::Args, Debug)]
pub struct SnapshotNowArgs {
    /// The SnapshotPolicy (recipe) to run.
    #[arg(long, value_name = "NAME")]
    pub policy: String,

    /// Name for the created Snapshot (default: <policy>-manual-<timestamp>).
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// kopia snapshot tag, repeatable (e.g. --tag reason=pre-upgrade).
    #[arg(long = "tag", value_name = "KEY=VALUE", value_parser = parse_key_val)]
    pub tags: Vec<(String, String)>,

    /// What happens to the kopia snapshot when this Snapshot CR is deleted
    /// (default: delete).
    #[arg(long, value_enum, value_name = "POLICY")]
    pub deletion_policy: Option<DeletionPolicyArg>,

    /// Pin the snapshot: exempt it from GFS retention until unpinned.
    #[arg(long)]
    pub pin: bool,

    /// Free-form text recorded on the kopia snapshot manifest
    /// (`snapshot create --description`).
    #[arg(long, value_name = "TEXT")]
    pub description: Option<String>,

    /// Mover Job retry budget (Job backoffLimit).
    #[arg(long, value_name = "N")]
    pub backoff_limit: Option<i32>,

    /// Wall-clock cap on the run in seconds (Job activeDeadlineSeconds).
    #[arg(long, value_name = "SECS")]
    pub active_deadline_seconds: Option<i64>,

    /// Seconds a mover pod may fail to start (e.g. ImagePullBackOff) before
    /// the run fails (failurePolicy.podStartupDeadlineSeconds).
    #[arg(long, value_name = "SECS")]
    pub pod_startup_deadline_seconds: Option<i64>,

    /// For a multi-repository policy: back up into only this repository
    /// instead of all of them.
    #[arg(long, value_name = "NAME")]
    pub repository: Option<String>,

    /// Wait for the Snapshot to reach Succeeded (exit 0) or Failed (exit 1).
    #[arg(long)]
    pub wait: bool,

    /// Stream the mover's logs while waiting (implies --wait).
    #[arg(long)]
    pub logs: bool,

    /// Give up waiting after this long (e.g. 90s, 30m, 1h; default 30m).
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<std::time::Duration>,
}

impl From<&SnapshotNowArgs> for SnapshotNowRequest {
    /// Total: `snapshot now` has no exactly-one-of group — every flag maps
    /// straight onto a request field. `--wait`/`--logs`/`--timeout` are the
    /// CLI's own and deliberately stay behind.
    fn from(args: &SnapshotNowArgs) -> Self {
        SnapshotNowRequest {
            policy: args.policy.clone(),
            name: args.name.clone(),
            tags: args.tags.clone(),
            deletion_policy: args.deletion_policy.map(Into::into),
            pin: args.pin,
            description: args.description.clone(),
            failure_policy: failure_policy_from(
                args.backoff_limit,
                args.active_deadline_seconds,
                args.pod_startup_deadline_seconds,
            ),
            repository: args.repository.clone(),
        }
    }
}

/// `--deletion-policy` values; mirrors `kopiur_api::DeletionPolicy`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeletionPolicyArg {
    /// Deleting the CR deletes the kopia snapshot.
    Delete,
    /// Deleting the CR keeps the kopia snapshot.
    Retain,
    /// Like retain, but also records the snapshot as orphaned.
    Orphan,
}

impl From<DeletionPolicyArg> for kopiur_api::DeletionPolicy {
    fn from(value: DeletionPolicyArg) -> Self {
        match value {
            DeletionPolicyArg::Delete => Self::Delete,
            DeletionPolicyArg::Retain => Self::Retain,
            DeletionPolicyArg::Orphan => Self::Orphan,
        }
    }
}

/// Parse a `key=value` tag argument.
fn parse_key_val(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) if !k.is_empty() => Ok((k.to_string(), v.to_string())),
        _ => Err(format!("expected KEY=VALUE, got {s:?}")),
    }
}

/// Parse a human duration (`90s`, `30m`, `1h`, or bare seconds), reusing the
/// API crate's parser so CLI and CRD duration strings agree.
fn parse_duration(s: &str) -> Result<std::time::Duration, String> {
    kopiur_api::parse_go_duration(s)
        .ok_or_else(|| format!("expected a duration like 90s, 30m or 1h, got {s:?}"))
}

/// `kubectl kopiur logs …`
#[derive(clap::Subcommand, Debug)]
pub enum LogsCommand {
    /// Logs of the mover Job backing a Snapshot.
    Snapshot(LogsArgs),
    /// Logs of the mover Job backing a Restore.
    Restore(LogsArgs),
}

/// Flags for `logs snapshot|restore`.
#[derive(clap::Args, Debug)]
pub struct LogsArgs {
    /// Name of the Snapshot/Restore CR.
    pub name: String,

    /// Keep streaming as new log lines arrive.
    #[arg(short = 'f', long)]
    pub follow: bool,

    /// Logs of the previous container instance (after an in-pod restart).
    #[arg(long)]
    pub previous: bool,

    /// Only the last N lines.
    #[arg(long, value_name = "N")]
    pub tail: Option<i64>,
}

/// Positional arguments shared by `suspend` and `resume`.
#[derive(clap::Args, Debug)]
pub struct SuspendArgs {
    /// The kind of resource to (un)suspend.
    #[arg(value_enum)]
    pub kind: SuspendableKindArg,
    /// Name of the resource.
    pub name: String,
}

/// `suspend`/`resume` KIND values; mirrors
/// [`kopiur_ops::suspend::SuspendableKind`], which the patch path and API
/// routing `match` exhaustively. Closed enum: a future suspendable kind cannot
/// compile until the conversion below names it too.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuspendableKindArg {
    /// SnapshotPolicy — `spec.suspend`.
    Policy,
    /// SnapshotSchedule — `spec.schedule.suspend`.
    Schedule,
    /// Repository — `spec.suspend`.
    Repository,
    /// ClusterRepository (cluster-scoped) — `spec.suspend`.
    #[value(alias = "clusterrepo")]
    ClusterRepository,
    /// RepositoryReplication — `spec.suspend`.
    Replication,
    /// SnapshotReplication — `spec.suspend`.
    #[value(alias = "snapshotreplication")]
    SnapshotReplication,
}

impl From<SuspendableKindArg> for kopiur_ops::suspend::SuspendableKind {
    fn from(value: SuspendableKindArg) -> Self {
        match value {
            SuspendableKindArg::Policy => Self::Policy,
            SuspendableKindArg::Schedule => Self::Schedule,
            SuspendableKindArg::Repository => Self::Repository,
            SuspendableKindArg::ClusterRepository => Self::ClusterRepository,
            SuspendableKindArg::Replication => Self::Replication,
            SuspendableKindArg::SnapshotReplication => Self::SnapshotReplication,
        }
    }
}

/// `kubectl kopiur snapshots …`
#[derive(clap::Subcommand, Debug)]
pub enum SnapshotsCommand {
    /// List Snapshots with policy/origin/size detail (richer than `kubectl get`).
    List(SnapshotsListArgs),
}

/// Filters for `snapshots list`.
#[derive(clap::Args, Debug)]
pub struct SnapshotsListArgs {
    /// Only snapshots produced from this SnapshotPolicy.
    #[arg(long, value_name = "NAME")]
    pub policy: Option<String>,

    /// Only snapshots with this origin.
    #[arg(long, value_enum, value_name = "ORIGIN")]
    pub origin: Option<OriginFilter>,

    /// Only snapshots stored in this Repository/ClusterRepository.
    #[arg(long, value_name = "NAME")]
    pub repository: Option<String>,

    /// Which repository kind --repository names.
    #[arg(
        long,
        value_enum,
        default_value_t,
        value_name = "KIND",
        requires = "repository"
    )]
    pub repository_kind: RepositoryKindArg,

    /// Namespace of the --repository, when it differs from the query scope
    /// (ignored for clusterrepository).
    #[arg(long, value_name = "NS", requires = "repository")]
    pub repository_namespace: Option<String>,
}

/// `--origin` values; mirrors `kopiur_api::Origin`'s wire encoding — ONE
/// filter variant per `Origin` variant (pinned by the variant-count test
/// against `Origin::ALL`, since nothing forces this enum at compile time).
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginFilter {
    /// Created by a SnapshotSchedule.
    Scheduled,
    /// Created manually (kubectl / this plugin / automation).
    Manual,
    /// Found by scanning the repository.
    Discovered,
    /// A discovered snapshot re-attached to a live SnapshotPolicy.
    Adopted,
    /// A copy created by a SnapshotReplication.
    Replicated,
}

impl From<OriginFilter> for kopiur_api::Origin {
    fn from(value: OriginFilter) -> Self {
        match value {
            OriginFilter::Scheduled => Self::Scheduled,
            OriginFilter::Manual => Self::Manual,
            OriginFilter::Discovered => Self::Discovered,
            OriginFilter::Adopted => Self::Adopted,
            OriginFilter::Replicated => Self::Replicated,
        }
    }
}

impl OriginFilter {
    /// The exact label value stamped by the operator
    /// (`kopiur.home-operations.com/origin`) — sourced from the api crate's
    /// single definition.
    pub fn label_value(self) -> &'static str {
        kopiur_api::Origin::from(self).label_value()
    }
}

/// clap value parser for `--access-mode`: only the four canonical Kubernetes
/// access modes are accepted, so a typo fails AT THE CLI with the valid set in
/// the message instead of surviving until the apiserver (or a provisioner)
/// rejects it. `PvcAccessMode::Unknown` exists solely for decoding legacy
/// stored data — it is never a valid input here.
fn parse_access_mode(s: &str) -> Result<kopiur_api::common::PvcAccessMode, String> {
    kopiur_api::common::PvcAccessMode::parse(s).ok_or_else(|| {
        format!(
            "{s:?} is not a Kubernetes access mode; use one of {}",
            kopiur_api::common::PvcAccessMode::CANONICAL.join(", ")
        )
    })
}

/// `--repository-kind` values; mirrors `kopiur_api::common::RepositoryKind`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RepositoryKindArg {
    /// The namespaced Repository CRD (the default).
    #[default]
    Repository,
    /// The cluster-scoped ClusterRepository CRD.
    #[value(alias = "clusterrepo")]
    ClusterRepository,
}

impl From<RepositoryKindArg> for kopiur_api::common::RepositoryKind {
    fn from(value: RepositoryKindArg) -> Self {
        match value {
            RepositoryKindArg::Repository => Self::Repository,
            RepositoryKindArg::ClusterRepository => Self::ClusterRepository,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("kubectl-kopiur").chain(args.iter().copied()))
    }

    #[test]
    fn suspend_parses_every_kind_including_aliases() {
        for (token, kind) in [
            ("policy", SuspendableKindArg::Policy),
            ("schedule", SuspendableKindArg::Schedule),
            ("repository", SuspendableKindArg::Repository),
            ("cluster-repository", SuspendableKindArg::ClusterRepository),
            ("clusterrepo", SuspendableKindArg::ClusterRepository),
            ("replication", SuspendableKindArg::Replication),
            (
                "snapshot-replication",
                SuspendableKindArg::SnapshotReplication,
            ),
            (
                "snapshotreplication",
                SuspendableKindArg::SnapshotReplication,
            ),
        ] {
            let cli = parse(&["suspend", token, "x"]).unwrap();
            match cli.command {
                Command::Suspend(a) => {
                    assert_eq!(a.kind, kind, "token {token}");
                    assert_eq!(a.name, "x");
                }
                other => panic!("expected suspend, got {other:?}"),
            }
        }
    }

    #[test]
    fn clap_kinds_convert_to_the_ops_kinds_they_name() {
        // A swapped arm here would suspend (or replicate) the wrong kind while
        // still parsing and printing the one the user asked for, so pin every
        // mapping rather than trusting the variant names to line up.
        use kopiur_ops::replication::ReplicationKind;
        use kopiur_ops::suspend::SuspendableKind;
        for (arg, kind) in [
            (SuspendableKindArg::Policy, SuspendableKind::Policy),
            (SuspendableKindArg::Schedule, SuspendableKind::Schedule),
            (SuspendableKindArg::Repository, SuspendableKind::Repository),
            (
                SuspendableKindArg::ClusterRepository,
                SuspendableKind::ClusterRepository,
            ),
            (
                SuspendableKindArg::Replication,
                SuspendableKind::Replication,
            ),
            (
                SuspendableKindArg::SnapshotReplication,
                SuspendableKind::SnapshotReplication,
            ),
        ] {
            assert_eq!(SuspendableKind::from(arg), kind, "{arg:?}");
        }
        assert_eq!(
            ReplicationKind::from(ReplicationKindArg::Repository),
            ReplicationKind::RepositoryReplication
        );
        assert_eq!(
            ReplicationKind::from(ReplicationKindArg::Snapshot),
            ReplicationKind::SnapshotReplication
        );
    }

    #[test]
    fn namespace_conflicts_with_all_namespaces() {
        let err = parse(&["snapshots", "list", "-n", "x", "-A"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn repository_kind_requires_repository() {
        let err = parse(&[
            "snapshots",
            "list",
            "--repository-kind",
            "cluster-repository",
        ])
        .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn snapshots_list_accepts_all_filters_and_globals_anywhere() {
        let cli = parse(&[
            "snapshots",
            "list",
            "--policy",
            "nightly",
            "--origin",
            "discovered",
            "--repository",
            "nas",
            "--repository-kind",
            "clusterrepo",
            "-o",
            "wide",
            "-A",
        ])
        .unwrap();
        assert!(cli.global.all_namespaces);
        assert_eq!(cli.global.output, crate::output::OutputFormat::Wide);
        let Command::Snapshots(SnapshotsCommand::List(args)) = cli.command else {
            panic!("expected snapshots list");
        };
        assert_eq!(args.policy.as_deref(), Some("nightly"));
        assert_eq!(args.origin, Some(OriginFilter::Discovered));
        assert_eq!(args.repository.as_deref(), Some("nas"));
        assert_eq!(args.repository_kind, RepositoryKindArg::ClusterRepository);
    }

    #[test]
    fn ls_parses_snapshot_path_and_transport_flags() {
        let cli = parse(&[
            "ls",
            "nightly-1",
            "sub/dir",
            "--session-ttl",
            "30m",
            "-o",
            "wide",
        ])
        .unwrap();
        let Command::Ls(args) = cli.command else {
            panic!("expected ls");
        };
        assert_eq!(args.common.snapshot, "nightly-1");
        assert_eq!(args.path.as_deref(), Some("sub/dir"));
        assert_eq!(
            args.common.ttl(),
            std::time::Duration::from_secs(30 * 60),
            "--session-ttl parses go-style durations"
        );
        assert!(!args.common.local);
    }

    #[test]
    fn session_ttl_defaults_to_fifteen_minutes() {
        let cli = parse(&["ls", "nightly-1"]).unwrap();
        let Command::Ls(args) = cli.command else {
            panic!("expected ls");
        };
        // Must equal the mover BrowseSessionOp wire default (900s).
        assert_eq!(args.common.ttl().as_secs(), 900);
        assert_eq!(
            args.common.ttl().as_secs(),
            kopiur_mover::workspec::BrowseSessionOp::default().ttl_seconds
        );
    }

    #[test]
    fn kopia_bin_requires_local() {
        let err = parse(&["cat", "s", "a.txt", "--kopia-bin", "/usr/bin/kopia"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
        let ok = parse(&[
            "cat",
            "s",
            "a.txt",
            "--local",
            "--kopia-bin",
            "/usr/bin/kopia",
        ])
        .unwrap();
        let Command::Cat(args) = ok.command else {
            panic!("expected cat");
        };
        assert!(args.common.local);
        assert_eq!(
            args.common.kopia_bin.as_deref(),
            Some(std::path::Path::new("/usr/bin/kopia"))
        );
    }

    #[test]
    fn download_takes_optional_dest_and_browse_takes_keep() {
        let cli = parse(&["download", "s", "sub/b.txt", "/tmp/b.txt"]).unwrap();
        let Command::Download(args) = cli.command else {
            panic!("expected download");
        };
        assert_eq!(args.path, "sub/b.txt");
        assert_eq!(
            args.dest.as_deref(),
            Some(std::path::Path::new("/tmp/b.txt"))
        );

        let cli = parse(&["browse", "s", "--keep"]).unwrap();
        let Command::Browse(args) = cli.command else {
            panic!("expected browse");
        };
        assert!(args.keep);
    }

    #[test]
    fn session_end_requires_exactly_one_of_snapshot_or_repository() {
        // Neither → required-group error.
        let err = parse(&["session", "end"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
        // Both → conflict.
        let err = parse(&["session", "end", "snap", "--repository", "nas"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        // Repository + kind alias works.
        let cli = parse(&[
            "session",
            "end",
            "--repository",
            "nas",
            "--repository-kind",
            "clusterrepo",
        ])
        .unwrap();
        let Command::Session(SessionCommand::End(args)) = cli.command else {
            panic!("expected session end");
        };
        assert_eq!(args.repository.as_deref(), Some("nas"));
        assert_eq!(args.repository_kind, RepositoryKindArg::ClusterRepository);
    }

    #[test]
    fn origin_filter_values_match_operator_label_values() {
        // These must equal the values the controller stamps on the origin label
        // (serde camelCase encoding of kopiur_api::Origin).
        for (filter, origin) in [
            (OriginFilter::Scheduled, kopiur_api::Origin::Scheduled),
            (OriginFilter::Manual, kopiur_api::Origin::Manual),
            (OriginFilter::Discovered, kopiur_api::Origin::Discovered),
            (OriginFilter::Adopted, kopiur_api::Origin::Adopted),
            (OriginFilter::Replicated, kopiur_api::Origin::Replicated),
        ] {
            let wire = serde_json::to_value(origin).unwrap();
            assert_eq!(wire, filter.label_value());
        }
    }

    #[test]
    fn origin_filter_covers_every_origin_variant() {
        // NOT compiler-forced: OriginFilter is a hand-mirrored clap enum, so a
        // new `Origin` variant added without a filter variant would silently
        // make `--origin` unable to select it (the pre-existing missing
        // `Adopted` was exactly this failure). Pin the counts together, and
        // require the mapping to reach every Origin variant.
        use clap::ValueEnum;
        let filters = OriginFilter::value_variants();
        assert_eq!(
            filters.len(),
            kopiur_api::Origin::ALL.len(),
            "OriginFilter must have one variant per kopiur_api::Origin variant"
        );
        for origin in kopiur_api::Origin::ALL {
            assert!(
                filters
                    .iter()
                    .any(|f| kopiur_api::Origin::from(*f) == *origin),
                "no OriginFilter maps to {origin:?}"
            );
        }
    }

    // --- flags → shared-layer requests ------------------------------------
    //
    // The conversions are where a flag goes missing silently: the builders in
    // `kopiur-ops` can only serialize what they were handed. These tests are
    // the "no flag dropped" guard at that seam.

    /// Parse a `restore` command line and take the args out of the tree.
    fn restore_args(flags: &[&str]) -> RestoreArgs {
        let cli = parse(&[&["restore"], flags].concat())
            .unwrap_or_else(|e| panic!("flags {flags:?} should parse: {e}"));
        match cli.command {
            Command::Restore(a) => *a,
            other => panic!("expected restore, got {other:?}"),
        }
    }

    /// The conversion for every source × target combination clap accepts (3×3):
    /// each pair must select the matching externally-tagged variant, and the
    /// source's own flags must ride along.
    #[test]
    fn restore_args_convert_for_every_source_target_combination() {
        let sources: [(&[&str], &str); 3] = [
            (
                &["--from-snapshot", "snap1", "--snapshot-namespace", "src"],
                "SnapshotRef",
            ),
            (
                &[
                    "--from-policy",
                    "pol1",
                    "--policy-namespace",
                    "src",
                    "--offset",
                    "2",
                ],
                "FromPolicy",
            ),
            (
                &[
                    "--identity",
                    "pg@media:/pvc/data",
                    "--repository",
                    "repo1",
                    "--as-of",
                    "2026-06-01T00:00:00Z",
                    "--offset",
                    "3",
                ],
                "Identity",
            ),
        ];
        let targets: [(&[&str], &str); 3] = [
            (&["--to-pvc", "existing"], "PvcRef"),
            (&["--create-pvc", "fresh", "--size", "1Gi"], "Pvc"),
            (&["--populator"], "Populator"),
        ];
        for (source_flags, source_kind) in sources {
            for (target_flags, target_kind) in targets {
                let flags: Vec<&str> = source_flags.iter().chain(target_flags).copied().collect();
                let args = restore_args(&flags);
                let req = RestoreRequest::try_from(&args).expect("valid target flags");
                assert_eq!(req.source.kind_str(), source_kind, "{flags:?}");
                assert_eq!(req.target.kind_str(), target_kind, "{flags:?}");
                // The source's and target's own flags survive the conversion.
                assert_source_flags_landed(&req.source);
                assert_target_flags_landed(&req.target);
            }
        }
    }

    /// Every source flag `restore_args_convert_for_every_source_target_combination`
    /// passes must reach the request, and every flag it does NOT pass must stay
    /// absent — a field silently replaced by `None` in the conversion has to
    /// fail here. Lifted out of the 3×3 loop so its asserts sit at nesting
    /// level 0 (the cognitive-complexity ratchet counts each one).
    fn assert_source_flags_landed(source: &RestoreSource) {
        match source {
            RestoreSource::SnapshotRef(r) => {
                assert_eq!(r.name, "snap1");
                assert_eq!(r.namespace.as_deref(), Some("src"));
            }
            RestoreSource::FromPolicy(p) => {
                assert_eq!(p.name, "pol1");
                assert_eq!(p.namespace.as_deref(), Some("src"));
                assert_eq!(p.offset, 2);
                assert!(p.source_path.is_none());
                assert!(p.as_of.is_none());
            }
            RestoreSource::Identity(i) => {
                assert_eq!(i.username, "pg");
                assert_eq!(i.hostname, "media");
                assert_eq!(i.source_path.as_deref(), Some("/pvc/data"));
                // The point-in-time selectors are identity's too, and are
                // `Option<i64>`/`Option<String>` here rather than fromPolicy's
                // defaulted `offset: i64`.
                assert_eq!(i.as_of.as_deref(), Some("2026-06-01T00:00:00Z"));
                assert_eq!(i.offset, Some(3));
                // `--snapshot-id` conflicts with --as-of/--offset at parse
                // time, so it gets its own case below; unset means absent.
                assert!(i.snapshot_id.is_none());
            }
        }
    }

    /// The target half of [`assert_source_flags_landed`].
    fn assert_target_flags_landed(target: &RestoreTarget) {
        match target {
            RestoreTarget::PvcRef(r) => assert_eq!(r.name, "existing"),
            RestoreTarget::Pvc(t) => {
                assert_eq!(t.name, "fresh");
                assert_eq!(t.capacity.as_deref(), Some("1Gi"));
            }
            RestoreTarget::Populator(_) => {}
            // No flag builds it (see `cli_builds_every_restore_target_it_supports`),
            // so a conversion that produced one is itself the bug.
            RestoreTarget::StreamExec(t) => panic!("the CLI never builds streamExec: {t:?}"),
        }
    }

    /// `--snapshot-id` pins an exact kopia snapshot on an identity source. It
    /// cannot ride the 3×3 case above — clap makes it conflict with
    /// `--as-of`/`--offset` — so it is guarded here, on the same seam: dropping
    /// `snapshot_id` from the conversion must fail a test.
    #[test]
    fn identity_snapshot_id_reaches_the_request() {
        let args = restore_args(&[
            "--identity",
            "pg@media:/pvc/data",
            "--repository",
            "nas",
            "--snapshot-id",
            "abc123",
            "--to-pvc",
            "data",
        ]);
        let req = RestoreRequest::try_from(&args).expect("valid target flags");
        let RestoreSource::Identity(identity) = &req.source else {
            panic!("expected identity, got {:?}", req.source);
        };
        assert_eq!(identity.snapshot_id.as_deref(), Some("abc123"));
        // The selectors it excludes stay absent.
        assert!(identity.as_of.is_none());
        assert!(identity.offset.is_none());
    }

    /// `--path` (repeatable) is the partial-restore selection (#689): every
    /// occurrence reaches `spec.selection.paths` in order, and no `--path`
    /// leaves `selection` absent (a whole-root restore).
    #[test]
    fn path_flags_reach_the_selection() {
        let args = restore_args(&[
            "--from-snapshot",
            "snap1",
            "--to-pvc",
            "mp3",
            "--path",
            "docs/report.odt",
            "--path",
            "music/album",
        ]);
        let req = RestoreRequest::try_from(&args).expect("valid flags");
        assert_eq!(
            req.selection,
            Some(PathSelection {
                paths: vec!["docs/report.odt".into(), "music/album".into()],
            })
        );

        let whole = restore_args(&["--from-snapshot", "snap1", "--to-pvc", "mp3"]);
        assert_eq!(RestoreRequest::try_from(&whole).unwrap().selection, None);
    }

    #[test]
    fn cli_builds_every_restore_target_it_supports() {
        // THE compile-time obligation. `RestoreTarget` is matched exhaustively
        // here, so a fifth variant cannot land without deciding whether the CLI
        // grows a flag for it or is documented as manifest-only. Without this,
        // a new target silently becomes unreachable from `kubectl kopiur restore`
        // and nothing says so.
        let flags_for = |t: &RestoreTarget| -> Option<Vec<&'static str>> {
            match t {
                RestoreTarget::PvcRef(_) => Some(vec!["--to-pvc", "existing"]),
                RestoreTarget::Pvc(_) => Some(vec!["--create-pvc", "fresh", "--size", "1Gi"]),
                RestoreTarget::Populator(_) => Some(vec!["--populator"]),
                // Manifest-only: piping a virtual file into a command in a running
                // Pod needs a selector, a container and an argv, which is a YAML
                // shape rather than a flag set. The refusal message names it.
                RestoreTarget::StreamExec(_) => None,
            }
        };

        // Each supported target's flags really do build that target.
        for (target, expected) in [
            (
                RestoreTarget::PvcRef(ObjectRef {
                    name: "existing".into(),
                    namespace: None,
                }),
                "PvcRef",
            ),
            (
                RestoreTarget::Pvc(PvcTemplate {
                    name: "fresh".into(),
                    storage_class_name: None,
                    capacity: Some("1Gi".into()),
                    access_modes: vec![],
                }),
                "Pvc",
            ),
            (RestoreTarget::Populator(PopulatorTarget {}), "Populator"),
        ] {
            let flags = flags_for(&target).expect("a supported target has flags");
            let mut all = vec!["--from-snapshot", "snap1"];
            all.extend_from_slice(&flags);
            let built = restore_target_from_args(&restore_args(&all)).expect("supported target");
            assert_eq!(built.kind_str(), expected, "{flags:?}");
            assert_eq!(built.kind_str(), target.kind_str());
        }
    }

    #[test]
    fn an_unresolvable_target_names_the_flags_and_the_manifest_only_one() {
        // clap should make this unreachable; if its group wiring ever regresses,
        // the CLI must print a sentence rather than panic with a backtrace.
        let mut args = restore_args(&["--from-snapshot", "snap1", "--populator"]);
        args.populator = false; // simulate the group letting "no target" through
        let err = RestoreRequest::try_from(&args).expect_err("no target is a refusal");
        let msg = err.to_string();
        assert!(msg.contains("(none)"), "names what was seen: {msg}");
        assert!(msg.contains("--to-pvc") && msg.contains("--create-pvc"));
        // The one target the CLI genuinely cannot build is named, so a user after
        // it is sent to the manifest instead of concluding it does not exist.
        assert!(msg.contains("streamExec"), "{msg}");
        assert!(
            msg.contains("https://kopiur.home-operations.com/stream-sources/"),
            "{msg}"
        );

        // More than one target is the same refusal, and lists both.
        let mut two = restore_args(&["--from-snapshot", "snap1", "--to-pvc", "existing"]);
        two.populator = true;
        let msg = restore_target_from_args(&two)
            .expect_err("two targets")
            .to_string();
        assert!(
            msg.contains("--to-pvc, --populator"),
            "lists every flag seen: {msg}"
        );
    }

    /// A `restore` invocation with EVERY flag set, for the two "no flag
    /// dropped" sweeps below. They are split so the option sweep's 13 asserts
    /// don't compound the other's cognitive complexity.
    fn all_flags_restore_args() -> RestoreArgs {
        restore_args(&[
            "--from-policy",
            "pol1",
            "--policy-namespace",
            "other",
            "--as-of",
            "2026-06-01T00:00:00Z",
            "--offset",
            "2",
            "--source-path",
            "/pvc/postgres-data",
            "--create-pvc",
            "fresh",
            "--size",
            "10Gi",
            "--storage-class",
            "fast",
            "--access-mode",
            "ReadWriteOnce",
            "--access-mode",
            "ReadOnlyMany",
            "--enable-file-deletion",
            "--ignore-permission-errors",
            "false",
            "--write-files-atomically",
            "true",
            "--parallel",
            "4",
            "--write-sparse-files",
            "true",
            "--skip-owners",
            "true",
            "--skip-permissions",
            "false",
            "--skip-times",
            "true",
            "--overwrite-files",
            "false",
            "--overwrite-directories",
            "false",
            "--overwrite-symlinks",
            "true",
            "--ignore-errors",
            "false",
            "--skip-existing",
            "true",
            "--credential-projection",
            "--on-missing-snapshot",
            "continue",
            "--wait-timeout",
            "5m",
            "--backoff-limit",
            "1",
            "--active-deadline-seconds",
            "600",
            "--pod-startup-deadline-seconds",
            "300",
            "--repository",
            "nas",
            "--repository-kind",
            "cluster-repository",
            "--repository-namespace",
            "infra",
            "--name",
            "my-restore",
        ])
    }

    /// The restore-options-dropped bug class, at the conversion: EVERY flag
    /// must land on the request.
    #[test]
    fn restore_args_conversion_drops_no_flag() {
        let req = RestoreRequest::try_from(&all_flags_restore_args()).expect("valid target flags");

        let RestoreSource::FromPolicy(source) = &req.source else {
            panic!("expected fromPolicy, got {:?}", req.source);
        };
        assert_eq!(source.name, "pol1");
        assert_eq!(source.namespace.as_deref(), Some("other"));
        assert_eq!(source.as_of.as_deref(), Some("2026-06-01T00:00:00Z"));
        assert_eq!(source.offset, 2);
        assert_eq!(source.source_path.as_deref(), Some("/pvc/postgres-data"));

        let RestoreTarget::Pvc(target) = &req.target else {
            panic!("expected created pvc, got {:?}", req.target);
        };
        assert_eq!(target.name, "fresh");
        assert_eq!(target.capacity.as_deref(), Some("10Gi"));
        assert_eq!(target.storage_class_name.as_deref(), Some("fast"));
        assert_eq!(
            target.access_modes,
            vec![
                kopiur_api::common::PvcAccessMode::ReadWriteOnce,
                kopiur_api::common::PvcAccessMode::ReadOnlyMany
            ]
        );

        let repository = req.repository.as_ref().expect("--repository set");
        assert_eq!(
            repository.kind,
            kopiur_api::common::RepositoryKind::ClusterRepository
        );
        assert_eq!(repository.name, "nas");
        assert_eq!(repository.namespace.as_deref(), Some("infra"));

        let policy = req.policy.as_ref().expect("policy set");
        assert_eq!(
            policy.on_missing_snapshot,
            Some(kopiur_api::OnMissingSnapshot::Continue)
        );
        assert_eq!(policy.wait_timeout.as_deref(), Some("5m"));

        let failure = req.failure_policy.as_ref().expect("failure policy set");
        assert_eq!(failure.backoff_limit, Some(1));
        assert_eq!(failure.active_deadline_seconds, Some(600));
        assert_eq!(failure.pod_startup_deadline_seconds, Some(300));

        assert!(req.credential_projection);
        assert_eq!(req.name.as_deref(), Some("my-restore"));
    }

    /// The same sweep for the 13 kopia restore-option flags, split into its own
    /// test so its assert count doesn't compound the one above's.
    #[test]
    fn restore_args_conversion_drops_no_option_flag() {
        let req = RestoreRequest::try_from(&all_flags_restore_args()).expect("valid target flags");
        let options = req.options.as_ref().expect("options set");
        assert!(options.enable_file_deletion);
        assert_eq!(options.ignore_permission_errors, Some(false));
        assert_eq!(options.write_files_atomically, Some(true));
        assert_eq!(options.parallel, Some(4));
        assert_eq!(options.write_sparse_files, Some(true));
        assert_eq!(options.skip_owners, Some(true));
        assert_eq!(options.skip_permissions, Some(false));
        assert_eq!(options.skip_times, Some(true));
        assert_eq!(options.overwrite_files, Some(false));
        assert_eq!(options.overwrite_directories, Some(false));
        assert_eq!(options.overwrite_symlinks, Some(true));
        assert_eq!(options.ignore_errors, Some(false));
        assert_eq!(options.skip_existing, Some(true));
    }

    /// A bare restore carries no optional noise into the request — an
    /// unset-flags default must stay `None`, not an empty sub-object.
    #[test]
    fn a_bare_restore_converts_to_an_empty_request() {
        let args = restore_args(&["--from-snapshot", "snap1", "--to-pvc", "data"]);
        let req = RestoreRequest::try_from(&args).expect("valid target flags");
        assert!(req.repository.is_none());
        assert!(req.options.is_none());
        assert!(req.policy.is_none());
        assert!(req.failure_policy.is_none());
        assert!(!req.credential_projection);
        assert!(req.name.is_none());
    }

    /// The same guard for `snapshot now`: every flag must reach the request,
    /// and the CLI-only ones (`--wait`/`--logs`/`--timeout`) must not.
    #[test]
    fn snapshot_now_args_conversion_drops_no_flag() {
        let cli = parse(&[
            "snapshot",
            "now",
            "--policy",
            "nightly",
            "--name",
            "pre-upgrade",
            "--tag",
            "reason=pre-upgrade",
            "--tag",
            "ticket=123",
            "--deletion-policy",
            "retain",
            "--pin",
            "--description",
            "before the upgrade",
            "--backoff-limit",
            "0",
            "--active-deadline-seconds",
            "120",
            "--pod-startup-deadline-seconds",
            "60",
            "--repository",
            "nas",
            "--wait",
            "--logs",
        ])
        .expect("should parse");
        let Command::Snapshot(SnapshotCommand::Now(args)) = cli.command else {
            panic!("expected snapshot now");
        };
        let req = SnapshotNowRequest::from(&args);
        assert_eq!(req.policy, "nightly");
        assert_eq!(req.name.as_deref(), Some("pre-upgrade"));
        assert_eq!(
            req.tags,
            vec![
                ("reason".to_string(), "pre-upgrade".to_string()),
                ("ticket".to_string(), "123".to_string()),
            ]
        );
        assert_eq!(
            req.deletion_policy,
            Some(kopiur_api::DeletionPolicy::Retain)
        );
        assert!(req.pin);
        assert_eq!(req.description.as_deref(), Some("before the upgrade"));
        let failure = req.failure_policy.as_ref().expect("failure policy set");
        assert_eq!(failure.backoff_limit, Some(0));
        assert_eq!(failure.active_deadline_seconds, Some(120));
        assert_eq!(failure.pod_startup_deadline_seconds, Some(60));
        assert_eq!(req.repository.as_deref(), Some("nas"));

        // A bare invocation carries nothing optional.
        let cli = parse(&["snapshot", "now", "--policy", "nightly"]).expect("should parse");
        let Command::Snapshot(SnapshotCommand::Now(args)) = cli.command else {
            panic!("expected snapshot now");
        };
        let bare = SnapshotNowRequest::from(&args);
        assert!(bare.name.is_none());
        assert!(bare.tags.is_empty());
        assert!(bare.deletion_policy.is_none());
        assert!(!bare.pin);
        assert!(bare.description.is_none());
        assert!(bare.failure_policy.is_none());
        assert!(bare.repository.is_none());
    }
}
