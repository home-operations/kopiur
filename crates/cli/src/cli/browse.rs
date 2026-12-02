//! Snapshot browsing: `ls`, `cat`, `download`, `browse`, and `session`.

use std::path::PathBuf;

use super::{RepositoryKindArg, parse_duration};

/// Flags shared by every snapshot-browsing command (`ls`/`cat`/`download`/
/// `browse`): which Snapshot to read and which transport to read it through.
#[derive(clap::Args, Debug)]
pub struct BrowseCommonArgs {
    /// The Snapshot object whose kopia snapshot to read.
    #[arg(value_name = "SNAPSHOT")]
    pub snapshot: String,

    /// How long the in-cluster session pod stays warm after connecting
    /// (e.g. 5m, 1h; default 15m). Repeated commands reuse the warm session.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub session_ttl: Option<std::time::Duration>,

    /// Read with a local kopia binary instead of an in-cluster session pod.
    /// Needs `get secrets` RBAC and a backend reachable from this machine.
    #[arg(long)]
    pub local: bool,

    /// Path to the local kopia binary (with --local; default: the
    /// KOPIUR_KOPIA_BINARY env var, then `kopia` on PATH).
    #[arg(long, value_name = "PATH", requires = "local")]
    pub kopia_bin: Option<PathBuf>,
}

impl BrowseCommonArgs {
    /// The effective session TTL: the flag, or the 15-minute default shared
    /// with the mover's `BrowseSessionOp` wire default.
    pub fn ttl(&self) -> std::time::Duration {
        self.session_ttl
            .unwrap_or(std::time::Duration::from_secs(900))
    }
}

/// Flags for `ls`.
#[derive(clap::Args, Debug)]
pub struct LsArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// Directory to list, relative to the snapshot root (default: the root).
    #[arg(value_name = "PATH")]
    pub path: Option<String>,
}

/// Flags for `cat`.
#[derive(clap::Args, Debug)]
pub struct CatArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// File to print, relative to the snapshot root.
    #[arg(value_name = "PATH")]
    pub path: String,
}

/// Flags for `download`.
#[derive(clap::Args, Debug)]
pub struct DownloadArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// File to download, relative to the snapshot root.
    #[arg(value_name = "PATH")]
    pub path: String,
    /// Local destination (default: the file's own name in the current directory).
    #[arg(value_name = "DEST")]
    pub dest: Option<PathBuf>,
}

/// Flags for `browse`.
#[derive(clap::Args, Debug)]
pub struct BrowseArgs {
    /// Snapshot + transport flags.
    #[command(flatten)]
    pub common: BrowseCommonArgs,
    /// Keep the session pod warm on exit (default: end it). A kept session
    /// expires after its TTL, or end it with `kubectl kopiur session end`.
    #[arg(long)]
    pub keep: bool,
}

/// `kubectl kopiur session …`
#[derive(clap::Subcommand, Debug)]
pub enum SessionCommand {
    /// End a repository's warm browse session (deletes its Job).
    End(SessionEndArgs),
}

/// Flags for `session end`: name a Snapshot (the session of its repository is
/// ended) or the repository directly.
#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("which").required(true)))]
pub struct SessionEndArgs {
    /// End the session of the repository this Snapshot lives in.
    #[arg(value_name = "SNAPSHOT", group = "which")]
    pub snapshot: Option<String>,

    /// End the session of this Repository/ClusterRepository directly.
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
}
