//! Flag value types and parsers shared across subcommand families: durations,
//! the repository kind, and the mover-Job failure controls.

use kopiur_api::common::FailurePolicy;

/// The mover-Job failure controls, or `None` when no flag set one (leaving the
/// operator's defaults). Shared by the `restore` and `snapshot now`
/// conversions, which take the identical three flags.
pub(super) fn failure_policy_from(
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

/// Parse a human duration (`90s`, `30m`, `1h`, or bare seconds), reusing the
/// API crate's parser so CLI and CRD duration strings agree.
pub(super) fn parse_duration(s: &str) -> Result<std::time::Duration, String> {
    kopiur_api::parse_go_duration(s)
        .ok_or_else(|| format!("expected a duration like 90s, 30m or 1h, got {s:?}"))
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
