//! `kubectl kopiur migrate volsync` — translate VolSync
//! ReplicationSource/ReplicationDestination objects into kopiur
//! SnapshotPolicy/SnapshotSchedule/Restore (+ optionally a Repository and
//! credential Secrets derived from the repository Secret). Two movers are
//! supported, with very different data semantics:
//!
//! * **restic** (upstream VolSync): config translation ONLY. A restic
//!   repository is NOT a kopia repository: no backup data is migrated, and the
//!   new kopiur repository starts empty. Keep VolSync running until kopiur's
//!   retention coverage suffices.
//! * **kopia** (the `perfectra1n/volsync` fork): the repository IS a kopia
//!   repository and is **adopted in place** — same backend, the existing
//!   Secret's `KOPIA_PASSWORD` referenced (never copied), all snapshots
//!   preserved, and the fork's snapshot identity pinned so history continues.

mod banner;
mod cluster;
mod destination;
pub mod io;
mod migration;
mod render;
mod repository;
mod source;

use banner::*;
use cluster::*;
use migration::*;
use render::*;
use repository::*;

use kopiur_ops::OpsError;

use crate::CmdOutput;
use crate::cli::{GlobalArgs, MigrateVolsyncArgs};
use crate::context::{self, KubeCtx};
use crate::error::CliError;
use io::{RawVolsync, SecretSource, VolsyncKind};

/// Validate flag combinations clap can't express declaratively. Runs before any
/// I/O so a misuse fails fast with an actionable message.
fn validate_args(global: &GlobalArgs, args: &MigrateVolsyncArgs) -> Result<(), CliError> {
    if global.all_namespaces {
        return Err(CliError::AllNamespacesNotApplicable {
            command: "migrate volsync",
        });
    }
    let offline = !args.filename.is_empty();
    let secrets_files = !args.secrets.is_empty();
    // R1: can't apply what you read from disk.
    if offline && args.apply {
        return Err(CliError::MigrationInput {
            what: "--apply cannot be combined with offline input (-f/--filename)".into(),
            fix: "drop --apply and `kubectl apply -f` the output yourself".into(),
        });
    }
    // R2: --out-dir writes files for review; it does not apply.
    if args.out_dir.is_some() && args.apply {
        return Err(CliError::MigrationInput {
            what: "--apply cannot be combined with --out-dir".into(),
            fix: "drop one of the two".into(),
        });
    }
    // R3: offline --resolve-secrets needs a Secret source.
    if offline && args.resolve_secrets && !secrets_files && !args.from_cluster_secrets {
        return Err(CliError::MigrationInput {
            what: "offline --resolve-secrets has no Secret source".into(),
            fix: "pass --secrets <file/dir>, --from-cluster-secrets, or --repository".into(),
        });
    }
    // R4: secret-source flags are meaningless without offline input.
    if !offline && (secrets_files || args.from_cluster_secrets) {
        return Err(CliError::MigrationInput {
            what: "--secrets/--from-cluster-secrets only apply to offline input".into(),
            fix: "add -f/--filename, or drop these flags".into(),
        });
    }
    // R6: stdin can only be read once.
    let uses_stdin = |v: &[std::path::PathBuf]| {
        v.iter()
            .any(|p| p.as_os_str() == crate::consts::STDIN_TOKEN)
    };
    if uses_stdin(&args.filename) && uses_stdin(&args.secrets) {
        return Err(CliError::MigrationInput {
            what: "stdin (-) was given for both -f and --secrets".into(),
            fix: "stdin can only be read once; put one of the two in a file".into(),
        });
    }
    Ok(())
}

/// The namespace for objects that don't carry their own (file input) and for
/// cluster scoping: the connected context's on cluster input, else `-n` (or
/// `default`).
fn fallback_namespace(ctx: Option<&KubeCtx>, offline: bool, global: &GlobalArgs) -> String {
    match (ctx, offline) {
        (Some(c), false) => c.namespace.clone(),
        _ => global
            .namespace
            .clone()
            .unwrap_or_else(|| "default".to_string()),
    }
}

/// Read every VolSync object (cluster or files), in a deterministic order.
async fn read_volsync(
    ctx: Option<&KubeCtx>,
    args: &MigrateVolsyncArgs,
    offline: bool,
    fallback_ns: &str,
) -> Result<Vec<RawVolsync>, CliError> {
    let mut all: Vec<RawVolsync> = if offline {
        io::parse_volsync(&args.filename, fallback_ns)?
    } else {
        let ctx = ctx.expect("client present for cluster input");
        let mut v = list_raw(ctx, VolsyncKind::Source).await?;
        if args.include_destinations {
            v.extend(list_raw(ctx, VolsyncKind::Destination).await?);
        }
        v
    };
    all.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(all)
}

/// The VolSync objects one run translates.
struct Selected {
    /// ReplicationSources (narrowed by `--name`), in deterministic order.
    sources: Vec<RawVolsync>,
    /// ReplicationDestinations — empty unless `--include-destinations`.
    destinations: Vec<RawVolsync>,
}

/// Pick the sources (narrowed by `--name`) and, with
/// `--include-destinations`, the destinations to translate. `Ok(None)` when
/// there is no source at all — nothing to migrate.
fn select_volsync(
    all: &[RawVolsync],
    args: &MigrateVolsyncArgs,
    offline: bool,
    fallback_ns: &str,
) -> Result<Option<Selected>, CliError> {
    let of_kind = |kind: VolsyncKind| -> Vec<RawVolsync> {
        all.iter().filter(|o| o.kind == kind).cloned().collect()
    };
    let mut sources = of_kind(VolsyncKind::Source);
    if let Some(name) = &args.name {
        sources.retain(|o| o.name == *name);
        if sources.is_empty() {
            return Err(CliError::Ops(OpsError::NotFound {
                kind: "ReplicationSource",
                plural: "replicationsources",
                name: name.clone(),
                scope: crate::error::scope_suffix(Some(fallback_ns)),
                scope_flag: if offline {
                    String::new()
                } else {
                    format!(" -n {fallback_ns}")
                },
            }));
        }
    }
    if sources.is_empty() {
        return Ok(None);
    }
    let destinations = if args.include_destinations {
        of_kind(VolsyncKind::Destination)
    } else {
        Vec::new()
    };
    Ok(Some(Selected {
        sources,
        destinations,
    }))
}

/// How repository Secrets resolve.
fn secret_source(
    args: &MigrateVolsyncArgs,
    offline: bool,
    ctx: Option<&KubeCtx>,
    fallback_ns: &str,
) -> Result<SecretSource, CliError> {
    Ok(if args.repository.is_some() {
        SecretSource::None
    } else if args.from_cluster_secrets || (!offline && args.resolve_secrets) {
        SecretSource::Cluster {
            client: ctx
                .expect("client present for cluster secrets")
                .client
                .clone(),
        }
    } else if offline && args.resolve_secrets {
        SecretSource::Files(io::parse_secrets(&args.secrets, fallback_ns)?)
    } else {
        // Unreachable: the repo_source group requires --repository or
        // --resolve-secrets, both handled above.
        SecretSource::None
    })
}

/// Run `migrate volsync`.
pub async fn run(global: &GlobalArgs, args: &MigrateVolsyncArgs) -> Result<CmdOutput, CliError> {
    validate_args(global, args)?;
    let offline = !args.filename.is_empty();

    // Connect only when a cluster is genuinely needed: cluster input, or the
    // offline hybrid that reads Secrets live. (Offline --apply is rejected, so
    // it never forces a connection.)
    let needs_client = !offline || (args.resolve_secrets && args.from_cluster_secrets);
    let ctx = if needs_client {
        Some(context::connect(global).await?)
    } else {
        None
    };
    let fallback_ns = fallback_namespace(ctx.as_ref(), offline, global);

    // --- gather VolSync objects (cluster or files), in a deterministic order ---
    let all = read_volsync(ctx.as_ref(), args, offline, &fallback_ns).await?;
    let Some(Selected {
        sources,
        destinations,
    }) = select_volsync(&all, args, offline, &fallback_ns)?
    else {
        let location = if offline {
            "the supplied files".to_string()
        } else {
            format!("namespace {fallback_ns}")
        };
        return Ok(CmdOutput::ok(format!(
            "no ReplicationSources found in {location}; nothing to migrate\n"
        )));
    };

    // --- translate: sources, then destinations (opt-in) ---
    let secrets = secret_source(args, offline, ctx.as_ref(), &fallback_ns)?;
    let inputs = RepoInputs {
        args,
        offline,
        secrets: &secrets,
    };
    let mut migration = Migration::default();
    for source in &sources {
        migration.add_source(source, &inputs).await?;
    }
    migration.finish_sources();
    for dest in &destinations {
        migration.add_destination(dest, &inputs).await?;
    }

    // --- report on stderr ---
    migration.report();
    if args.strict && migration.any_unmappable() {
        eprintln!("\n--strict: unmappable fields present (see above); not emitting");
        return Ok(CmdOutput {
            text: String::new(),
            exit: 1,
        });
    }

    let flat = migration.flat();
    if args.apply {
        let ctx = ctx.as_ref().expect("client present for --apply");
        apply_objects(ctx, &flat).await?;
    }

    // --- emit: one file per source (+ _shared.yaml), or the stdout stream ---
    if let Some(dir) = &args.out_dir {
        let files = migration.out_dir_files()?;
        io::write_files(dir, &files, args.force).await?;
        let mut summary = format!("wrote {} file(s) to {}:\n", files.len(), dir.display());
        for (name, _) in &files {
            summary.push_str(&format!("  {name}\n"));
        }
        return Ok(CmdOutput::ok(summary));
    }

    Ok(CmdOutput::ok(render_yaml(
        &flat,
        &compose_banner(migration.saw_restic, migration.saw_kopia),
    )?))
}

#[cfg(test)]
mod tests;
