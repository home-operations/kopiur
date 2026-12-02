//! `kubectl kopiur status`

use super::RepositoryKindArg;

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
