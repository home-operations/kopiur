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
mod tests;
