//! `kubectl kopiur logs …`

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
