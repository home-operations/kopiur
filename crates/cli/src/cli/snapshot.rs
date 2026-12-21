//! `kubectl kopiur snapshot …`

use kopiur_ops::actions::snapshot::SnapshotNowRequest;

use super::{failure_policy_from, parse_duration};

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

    /// Name for the created Snapshot (default: <policy>-manual-<timestamp>,
    /// with <policy> truncated and hashed to keep the name within 57 characters).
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
pub(super) fn parse_key_val(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) if !k.is_empty() => Ok((k.to_string(), v.to_string())),
        _ => Err(format!("expected KEY=VALUE, got {s:?}")),
    }
}
