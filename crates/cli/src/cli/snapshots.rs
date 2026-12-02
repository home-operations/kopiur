//! `kubectl kopiur snapshots …`

use super::RepositoryKindArg;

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
