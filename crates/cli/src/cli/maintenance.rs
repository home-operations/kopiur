//! `kubectl kopiur maintenance …`

use super::{RepositoryKindArg, parse_duration};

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
