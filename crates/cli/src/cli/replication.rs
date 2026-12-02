//! `kubectl kopiur replication …`

use super::parse_duration;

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
