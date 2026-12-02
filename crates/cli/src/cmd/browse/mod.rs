//! `kubectl kopiur ls|cat|download|browse|session end` — the read-only
//! snapshot data-plane.
//!
//! The reads themselves — the [`SnapshotAccess`] trait, the path walk, the
//! manifest parsing — live in [`kopiur_ops::browse`], shared with the web UI.
//! What lives here is the CLI's own surface: the two transports it can choose
//! between, the rendering, the REPL, and writing files to the user's machine.
//! - [`session::ExecSession`] (default): a warm in-cluster mover Job holds a
//!   **read-only** repository connection; reads are pod-exec'd through the
//!   closed [`SessionCmd`] surface. Credentials never leave the cluster.
//! - [`local::LocalSession`] (`--local`): a local kopia binary connects
//!   read-only from this machine (credentials are fetched here; needs
//!   `get secrets` + backend reachability).

pub mod local;
mod render;
mod repl;
pub mod resolve;
pub mod session;
mod transport;

pub use render::*;
pub use repl::*;
pub use transport::*;

use std::path::{Path, PathBuf};

use tokio::io::AsyncWriteExt;

use kopiur_kopia::{DirEntry, ObjectId};
use kopiur_ops::OpsError;
use kopiur_ops::browse::{SnapshotAccess, validate_rel_path, walk_to_dir, walk_to_file};

use crate::CmdOutput;
use crate::cli::{CatArgs, DownloadArgs, LsArgs, SessionEndArgs};
use crate::context::{KubeCtx, Scope};
use crate::error::CliError;
use crate::output::OutputFormat;

/// Refuse `-A` for the single-object browse commands.
fn reject_all_namespaces(ctx: &KubeCtx, command: &'static str) -> Result<(), CliError> {
    match &ctx.scope {
        Scope::All => Err(CliError::AllNamespacesNotApplicable { command }),
        Scope::Namespace(_) => Ok(()),
    }
}

/// `kubectl kopiur ls <SNAPSHOT> [PATH]`.
pub async fn ls(ctx: &KubeCtx, args: &LsArgs, output: OutputFormat) -> Result<CmdOutput, CliError> {
    reject_all_namespaces(ctx, "ls")?;
    let components = validate_rel_path(args.path.as_deref().unwrap_or(""))?;
    let target = resolve::resolve(
        ctx,
        &ctx.namespace,
        &args.common.snapshot,
        transport_of(&args.common),
    )
    .await?;
    let mut access = open_transport(ctx, &args.common, &target).await?;
    let root = access.snapshot_root(&target.kopia_snapshot_id).await?;
    let (_oid, manifest) = walk_to_dir(&mut access, &root, &components).await?;
    Ok(CmdOutput::ok(render_manifest(&manifest, output)?))
}

/// `kubectl kopiur cat <SNAPSHOT> <PATH>` — stream one file to stdout.
pub async fn cat(ctx: &KubeCtx, args: &CatArgs) -> Result<CmdOutput, CliError> {
    reject_all_namespaces(ctx, "cat")?;
    let components = validate_rel_path(&args.path)?;
    let target = resolve::resolve(
        ctx,
        &ctx.namespace,
        &args.common.snapshot,
        transport_of(&args.common),
    )
    .await?;
    let mut access = open_transport(ctx, &args.common, &target).await?;
    let root = access.snapshot_root(&target.kopia_snapshot_id).await?;
    let (oid, _entry) = walk_to_file(&mut access, &root, &components, &args.path).await?;
    let mut stdout = tokio::io::stdout();
    access.read_file(&oid, &mut stdout).await?;
    stdout.flush().await.map_err(|source| CliError::LocalIo {
        what: "flushing stdout".to_string(),
        source,
    })?;
    Ok(CmdOutput {
        text: String::new(),
        exit: 0,
    })
}

/// `kubectl kopiur download <SNAPSHOT> <PATH> [DEST]` — write one file
/// locally, verifying the byte count against the manifest.
pub async fn download(ctx: &KubeCtx, args: &DownloadArgs) -> Result<CmdOutput, CliError> {
    reject_all_namespaces(ctx, "download")?;
    let components = validate_rel_path(&args.path)?;
    let target = resolve::resolve(
        ctx,
        &ctx.namespace,
        &args.common.snapshot,
        transport_of(&args.common),
    )
    .await?;
    let mut access = open_transport(ctx, &args.common, &target).await?;
    let root = access.snapshot_root(&target.kopia_snapshot_id).await?;
    let (oid, entry) = walk_to_file(&mut access, &root, &components, &args.path).await?;

    let dest: PathBuf = match &args.dest {
        Some(d) => d.clone(),
        // Default: the file's own name in the current directory.
        None => PathBuf::from(
            components
                .last()
                .expect("walk_to_file rejects empty paths")
                .clone(),
        ),
    };
    eprintln!("downloading {} to {}…", args.path, dest.display());
    let written = download_to_file(&mut access, &oid, &entry, &args.path, &dest).await?;
    Ok(CmdOutput::ok(format!(
        "wrote {written} bytes to {}\n",
        dest.display()
    )))
}

/// Stream `entry` into `dest`, verifying the byte count against the manifest
/// size when present. A mismatch removes the partial file and errors.
async fn download_to_file<A: SnapshotAccess<Error = CliError> + ?Sized>(
    access: &mut A,
    oid: &ObjectId,
    entry: &DirEntry,
    path: &str,
    dest: &Path,
) -> Result<u64, CliError> {
    // Stream into a sibling `.part` file and rename on success: a failed or
    // short download must never destroy an existing file at `dest`.
    let part = dest.with_extension(match dest.extension() {
        Some(ext) => format!("{}.part", ext.to_string_lossy()),
        None => "part".to_string(),
    });
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|source| CliError::LocalIo {
            what: format!("creating {}", part.display()),
            source,
        })?;
    let cleanup_part = |part: std::path::PathBuf| async move {
        let _ = tokio::fs::remove_file(&part).await;
    };
    let written = match access.read_file(oid, &mut file).await {
        Ok(n) => n,
        Err(e) => {
            // Never leave a partial file behind on a failed stream.
            drop(file);
            cleanup_part(part).await;
            return Err(e);
        }
    };
    if let Err(source) = file.flush().await {
        drop(file);
        cleanup_part(part.clone()).await;
        return Err(CliError::LocalIo {
            what: format!("flushing {}", part.display()),
            source,
        });
    }
    drop(file);
    if let Some(expected) = entry.size
        && expected >= 0
        && written != expected as u64
    {
        cleanup_part(part).await;
        return Err(CliError::DownloadIncomplete {
            path: path.to_string(),
            expected,
            actual: written,
            dest: dest.display().to_string(),
        });
    }
    tokio::fs::rename(&part, dest)
        .await
        .map_err(|source| CliError::LocalIo {
            what: format!("renaming {} to {}", part.display(), dest.display()),
            source,
        })?;
    Ok(written)
}

// --- the interactive browse REPL -------------------------------------------

/// `kubectl kopiur session end <SNAPSHOT|--repository NAME>`.
pub async fn session_end(ctx: &KubeCtx, args: &SessionEndArgs) -> Result<CmdOutput, CliError> {
    reject_all_namespaces(ctx, "session end")?;
    // Resolve which repository's session to end. clap enforces exactly one
    // selector; the match stays exhaustive over the two.
    //
    // `ns` is where the session Job lives: the Snapshot's namespace, or the
    // operator namespace for a ClusterRepository with `execution.mode: Central`.
    let (kind, repo_namespace, repo_name, ns) = match (&args.snapshot, &args.repository) {
        (Some(snapshot), None) => {
            let target = resolve::resolve(
                ctx,
                &ctx.namespace,
                snapshot,
                resolve::SessionTransport::Pod,
            )
            .await?;
            (
                target.repo.kind,
                target.repo.namespace.clone(),
                target.repo.name,
                target.session_namespace,
            )
        }
        (None, Some(repository)) => {
            let kind = args.repository_kind.into();
            let repo = resolve::resolve_repo(ctx, kind, repository).await?;
            let ns = resolve::session_namespace_for(
                ctx,
                &repo,
                &ctx.namespace,
                &resolve::OperatorNamespace::DiscoverFromControllerDeployment,
            )
            .await?;
            (repo.kind, repo.namespace.clone(), repo.name, ns)
        }
        // Unreachable thanks to the clap group, but the match stays total.
        _ => {
            return Err(OpsError::AmbiguousTarget {
                what: "session end needs exactly one of SNAPSHOT or --repository".to_string(),
                candidates: "pass one of them".to_string(),
            }
            .into());
        }
    };

    match session::find_session_job(ctx, &ns, kind, repo_namespace.as_deref(), &repo_name).await? {
        Some(job) => {
            let job_name = kube::ResourceExt::name_any(&job);
            session::delete_session(ctx, &ns, &job_name).await?;
            Ok(CmdOutput::ok(format!(
                "session {job_name} ended (Job deleted)\n"
            )))
        }
        None => Ok(CmdOutput::ok(format!(
            "no browse session open for {} {repo_name} in namespace {ns}; nothing to end\n",
            kind.kind_str()
        ))),
    }
}

#[cfg(test)]
mod tests;
