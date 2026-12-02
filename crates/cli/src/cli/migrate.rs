//! `kubectl kopiur migrate …`

use std::path::PathBuf;

use super::RepositoryKindArg;

/// `kubectl kopiur migrate …`
#[derive(clap::Subcommand, Debug)]
pub enum MigrateCommand {
    /// Translate VolSync ReplicationSources/Destinations into kopiur
    /// SnapshotPolicy/SnapshotSchedule/Restore manifests. restic sources move
    /// config only (the kopiur repository starts empty); kopia sources
    /// (perfectra1n/volsync fork) reuse the existing repository and its snapshots.
    Volsync(MigrateVolsyncArgs),
}

/// Flags for `migrate volsync`.
#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("repo_source").required(true)))]
pub struct MigrateVolsyncArgs {
    /// Translate only this ReplicationSource (default: all in the namespace).
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// Point the translated policies at this existing kopiur repository.
    #[arg(long, value_name = "NAME", group = "repo_source")]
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

    /// Read each repository Secret and emit a kopiur Repository from it.
    /// restic: also emits credential Secrets with a REPLACE_ME kopia password
    /// you must set. kopia (fork): reuses the existing repository and Secret.
    #[arg(long, group = "repo_source")]
    pub resolve_secrets: bool,

    /// Also translate ReplicationDestinations into deploy-or-restore Restores.
    #[arg(long)]
    pub include_destinations: bool,

    /// Exit 1 without output if any field cannot be translated. Not allowed
    /// with --resolve-secrets.
    #[arg(long, conflicts_with = "resolve_secrets")]
    pub strict: bool,

    /// Apply the translated objects (refused while any REPLACE_ME remains).
    #[arg(long)]
    pub apply: bool,

    // --- offline / GitOps mode ---
    /// Read VolSync objects from these YAML files, directories, or `-` (stdin)
    /// instead of the cluster. Repeatable; no kubeconfig needed.
    #[arg(short = 'f', long = "filename", value_name = "PATH")]
    pub filename: Vec<PathBuf>,

    /// Read repository Secrets from these plaintext Secret YAML files,
    /// directories, or `-`. Repeatable. Use with --resolve-secrets and -f.
    #[arg(long, value_name = "PATH", requires = "resolve_secrets")]
    pub secrets: Vec<PathBuf>,

    /// With -f, still fetch referenced Secrets from the cluster (needs a
    /// kubeconfig). Alternative to --secrets.
    #[arg(long, requires = "resolve_secrets", conflicts_with = "secrets")]
    pub from_cluster_secrets: bool,

    /// Write one YAML file per ReplicationSource (plus _shared.yaml for derived
    /// Repositories/Secrets) into this directory instead of stdout.
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,

    /// Permit overwriting existing files in --out-dir.
    #[arg(long)]
    pub force: bool,
}
