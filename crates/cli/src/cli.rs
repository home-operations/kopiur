//! The clap command tree. Parsing only — every command's behavior lives in
//! `crate::cmd`, taking the parsed args as input, so the flag→action mapping
//! is unit-testable without a cluster.

mod browse;
mod doctor;
mod logs;
mod maintenance;
mod migrate;
mod replication;
mod restore;
mod restore_request;
mod snapshot;
mod snapshots;
mod status;
mod suspend;
mod values;

pub use browse::*;
pub use doctor::*;
pub use logs::*;
pub use maintenance::*;
pub use migrate::*;
pub use replication::*;
pub use restore::*;
pub use snapshot::*;
pub use snapshots::*;
pub use status::*;
pub use suspend::*;
pub use values::*;

use std::path::PathBuf;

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

#[cfg(test)]
mod tests;
