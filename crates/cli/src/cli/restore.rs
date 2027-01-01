//! `kubectl kopiur restore`: its flags and their value parsers.

use super::{RepositoryKindArg, parse_duration};

/// Flags for `restore`: exactly one source, exactly one target (both enforced at
/// parse time).
///
/// The source flags cover `RestoreSource` completely. The target flags cover
/// three of `RestoreTarget`'s four variants — `streamExec` is manifest-only, and
/// `cmd::restore::restore_target_from_args` refuses with a message that says so
/// rather than pretending the mapping is total.
#[derive(clap::Args, Debug)]
#[command(
    group(clap::ArgGroup::new("source").required(true)),
    group(clap::ArgGroup::new("target").required(true))
)]
pub struct RestoreArgs {
    // --- source (exactly one) ---
    /// Restore from this Snapshot CR (scheduled, manual, or discovered).
    #[arg(long, value_name = "SNAPSHOT", group = "source")]
    pub from_snapshot: Option<String>,

    /// Restore the latest snapshot of this SnapshotPolicy (works even with no
    /// Snapshot CR present).
    #[arg(long, value_name = "POLICY", group = "source")]
    pub from_policy: Option<String>,

    /// Restore from a raw kopia identity (user@host[:path]), e.g. snapshots
    /// not written by kopiur. Requires --repository. Give the identity as kopia
    /// recorded it, with the full path: behind a kopia server with
    /// `snapshotIdentity: Login` that is the server login's, shown by
    /// `snapshots list -o wide`.
    #[arg(
        long,
        value_name = "USER@HOST[:PATH]",
        group = "source",
        value_parser = parse_identity,
        requires = "repository"
    )]
    pub identity: Option<IdentityArg>,

    /// Namespace of the --from-snapshot Snapshot (default: the restore's).
    #[arg(long, value_name = "NS", requires = "from_snapshot")]
    pub snapshot_namespace: Option<String>,

    /// Namespace of the --from-policy SnapshotPolicy (default: the restore's).
    #[arg(long, value_name = "NS", requires = "from_policy")]
    pub policy_namespace: Option<String>,

    /// Point-in-time: newest snapshot at or before this RFC3339 timestamp
    /// (--from-policy / --identity only).
    #[arg(long, value_name = "RFC3339", conflicts_with = "from_snapshot")]
    pub as_of: Option<String>,

    /// 0 = latest, 1 = previous, … (--from-policy / --identity only).
    #[arg(long, value_name = "N", conflicts_with = "from_snapshot")]
    pub offset: Option<i64>,

    /// The kopia source path to read (--from-policy only), e.g. /pvc/<member>:
    /// the policy's own path, on every repository.
    /// Needed to restore a pvcSelector member into a differently-named PVC or
    /// another namespace.
    // `requires` alone is satisfied by ANY member of the `source` group in clap
    // (`--from-snapshot … --source-path` parsed), so the other sources are
    // named as explicit conflicts too.
    #[arg(
        long,
        value_name = "KOPIA_PATH",
        requires = "from_policy",
        conflicts_with_all = ["from_snapshot", "identity"]
    )]
    pub source_path: Option<String>,

    /// Pin an exact kopia snapshot ID (--identity only; excludes --as-of/--offset).
    #[arg(
        long,
        value_name = "ID",
        requires = "identity",
        conflicts_with_all = ["as_of", "offset"]
    )]
    pub snapshot_id: Option<String>,

    // --- repository (required with --identity, optional override otherwise) ---
    /// The Repository/ClusterRepository holding the snapshot (required with
    /// --identity; otherwise derived from the source).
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

    /// Namespace of the --repository (ignored for cluster-repository).
    #[arg(long, value_name = "NS", requires = "repository")]
    pub repository_namespace: Option<String>,

    // --- target (exactly one) ---
    /// Write into this existing PVC.
    #[arg(long, value_name = "PVC", group = "target")]
    pub to_pvc: Option<String>,

    /// Have the operator create this PVC as the target. Requires --size.
    #[arg(long, value_name = "NAME", group = "target", requires = "size")]
    pub create_pvc: Option<String>,

    /// Populator mode: a PVC claims the restore later via `spec.dataSourceRef`.
    #[arg(long, group = "target")]
    pub populator: bool,

    /// Requested size of the created PVC (e.g. 10Gi).
    #[arg(long, value_name = "SIZE", requires = "create_pvc")]
    pub size: Option<String>,

    /// StorageClass of the created PVC (default: the cluster default).
    #[arg(long, value_name = "CLASS", requires = "create_pvc")]
    pub storage_class: Option<String>,

    /// Access mode of the created PVC, repeatable (e.g. ReadWriteOnce).
    #[arg(
        long = "access-mode",
        value_name = "MODE",
        requires = "create_pvc",
        value_parser = parse_access_mode
    )]
    pub access_modes: Vec<kopiur_api::common::PvcAccessMode>,

    // --- partial restore ---
    /// Restore only this path out of the snapshot (a file or a directory,
    /// relative to the snapshot root, e.g. `docs/report.odt`), to the same
    /// relative location in the target; repeatable. Sibling files in the target
    /// are left untouched. Default: restore everything.
    #[arg(long = "path", value_name = "PATH")]
    pub paths: Vec<String>,

    // --- kopia restore options ---
    /// Delete files in the target that are not in the snapshot (exact mirror;
    /// default is additive restore). With `--path`, scoped to each selected
    /// directory.
    #[arg(long)]
    pub enable_file_deletion: bool,

    /// Whether permission errors are tolerated (operator default: true).
    #[arg(long, value_name = "BOOL")]
    pub ignore_permission_errors: Option<bool>,

    /// Whether files are written atomically (operator default: true).
    #[arg(long, value_name = "BOOL")]
    pub write_files_atomically: Option<bool>,

    /// Restore parallelism (kopia default: 8; 1 disables parallelism).
    #[arg(long, value_name = "N")]
    pub parallel: Option<u32>,

    /// Whether restored files are written sparsely (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub write_sparse_files: Option<bool>,

    /// Whether file owners are skipped during restore (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_owners: Option<bool>,

    /// Whether file permissions are skipped during restore (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_permissions: Option<bool>,

    /// Whether file times are skipped during restore (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_times: Option<bool>,

    /// Whether existing files in the target are overwritten (kopia default: true).
    #[arg(long, value_name = "BOOL")]
    pub overwrite_files: Option<bool>,

    /// Whether existing directories in the target are overwritten (kopia default: true).
    #[arg(long, value_name = "BOOL")]
    pub overwrite_directories: Option<bool>,

    /// Whether existing symlinks in the target are overwritten (kopia default: true).
    #[arg(long, value_name = "BOOL")]
    pub overwrite_symlinks: Option<bool>,

    /// Whether all restore errors are ignored (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub ignore_errors: Option<bool>,

    /// Whether files/symlinks already present in the target are skipped (kopia default: false).
    #[arg(long, value_name = "BOOL")]
    pub skip_existing: Option<bool>,

    // --- credential projection ---
    /// Copy the repository's credential Secret(s) into this restore's
    /// namespace. For a ClusterRepository, needs `credentialProjection.allowed`.
    #[arg(long)]
    pub credential_projection: bool,

    // --- missing-snapshot policy ---
    /// What to do when no snapshot matches (operator default: fail, except
    /// continue for --from-policy).
    #[arg(long, value_enum, value_name = "MODE")]
    pub on_missing_snapshot: Option<OnMissingSnapshotArg>,

    /// How long the operator waits for the source snapshot to appear (e.g. 5m).
    #[arg(long, value_name = "DURATION", value_parser = parse_go_duration_string)]
    pub wait_timeout: Option<String>,

    // --- mover Job limits ---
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

    // --- invocation ---
    /// Name for the created Restore (default: restore-<source>-<timestamp>,
    /// with <source> truncated and hashed to keep the name within 57 characters).
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// Wait for the Restore to reach Completed (exit 0) or Failed (exit 1).
    #[arg(long)]
    pub wait: bool,

    /// Stream the mover's logs while waiting (implies --wait).
    #[arg(long)]
    pub logs: bool,

    /// Give up waiting after this long (e.g. 90s, 30m, 1h; default 30m).
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<std::time::Duration>,
}

/// A parsed `--identity user@host[:path]` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityArg {
    /// The kopia username.
    pub username: String,
    /// The kopia hostname.
    pub hostname: String,
    /// The kopia source path; absent matches any path for the identity.
    pub source_path: Option<String>,
}

/// Parse `user@host[:path]` into an [`IdentityArg`].
pub(super) fn parse_identity(s: &str) -> Result<IdentityArg, String> {
    let (username, rest) = s
        .split_once('@')
        .ok_or_else(|| format!("expected USER@HOST[:PATH], got {s:?}"))?;
    if username.is_empty() {
        return Err(format!("empty username in {s:?}"));
    }
    let (hostname, source_path) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p.to_string())),
        None => (rest, None),
    };
    if hostname.is_empty() {
        return Err(format!("empty hostname in {s:?}"));
    }
    if let Some(p) = &source_path
        && p.is_empty()
    {
        return Err(format!("empty path after ':' in {s:?}"));
    }
    Ok(IdentityArg {
        username: username.to_string(),
        hostname: hostname.to_string(),
        source_path,
    })
}

/// Validate a Go-style duration (`90s`, `5m`, `1h`) but keep the original
/// string — `spec.policy.waitTimeout` carries it verbatim.
pub(super) fn parse_go_duration_string(s: &str) -> Result<String, String> {
    kopiur_api::parse_go_duration(s)
        .map(|_| s.to_string())
        .ok_or_else(|| format!("expected a duration like 90s, 5m or 1h, got {s:?}"))
}

/// `--on-missing-snapshot` values; mirrors `kopiur_api::OnMissingSnapshot`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnMissingSnapshotArg {
    /// Fail the restore when no snapshot matches (fail-closed).
    Fail,
    /// Proceed without restoring (deploy-or-restore).
    Continue,
}

impl From<OnMissingSnapshotArg> for kopiur_api::OnMissingSnapshot {
    fn from(value: OnMissingSnapshotArg) -> Self {
        match value {
            OnMissingSnapshotArg::Fail => Self::Fail,
            OnMissingSnapshotArg::Continue => Self::Continue,
        }
    }
}

/// clap value parser for `--access-mode`: only the four canonical Kubernetes
/// access modes are accepted, so a typo fails AT THE CLI with the valid set in
/// the message instead of surviving until the apiserver (or a provisioner)
/// rejects it. `PvcAccessMode::Unknown` exists solely for decoding legacy
/// stored data — it is never a valid input here.
pub(super) fn parse_access_mode(s: &str) -> Result<kopiur_api::common::PvcAccessMode, String> {
    kopiur_api::common::PvcAccessMode::parse(s).ok_or_else(|| {
        format!(
            "{s:?} is not a Kubernetes access mode; use one of {}",
            kopiur_api::common::PvcAccessMode::CANONICAL.join(", ")
        )
    })
}
