//! `kubectl kopiur doctor`

use super::parse_duration;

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
