//! `kubectl kopiur suspend` / `resume`.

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
