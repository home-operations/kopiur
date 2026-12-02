//! The interactive `browse` REPL: navigation state, command dispatch, and the
//! `browse` entry point.

use std::path::PathBuf;

use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use kopiur_kopia::ObjectId;
use kopiur_kopia::model::EntryKind;
use kopiur_ops::OpsError;
use kopiur_ops::browse::{SnapshotAccess, parse_oid, validate_rel_path, walk_to_dir, walk_to_file};

use super::{
    Transport, download_to_file, open_transport, reject_all_namespaces, render_manifest,
    transport_of,
};
use crate::CmdOutput;
use crate::cli::BrowseArgs;
use crate::context::KubeCtx;
use crate::error::CliError;
use crate::output::OutputFormat;

/// REPL navigation state: the root oid plus the stack of entered directories.
pub struct ReplState {
    root_oid: ObjectId,
    /// `(name, oid)` of each directory below the root, in order.
    stack: Vec<(String, ObjectId)>,
}

/// What one REPL step decided.
#[derive(Debug)]
pub enum ReplOutcome {
    /// Keep reading commands.
    Continue,
    /// Leave the REPL.
    Quit,
}

/// The REPL help text.
pub(super) const REPL_HELP: &str = "commands:\n  ls            list the current directory\n  cd <dir>      enter a directory (cd .. to go up)\n  cat <file>    print a file to stdout\n  get <file> [dest]  download a file\n  pwd           print the current path\n  help          this help\n  quit          leave (also: exit, q, ctrl-d)\n";

impl ReplState {
    /// Start at the snapshot root.
    pub fn new(root_oid: ObjectId) -> Self {
        ReplState {
            root_oid,
            stack: Vec::new(),
        }
    }

    /// The current path, `/`-rooted for display.
    pub fn pwd(&self) -> String {
        if self.stack.is_empty() {
            "/".to_string()
        } else {
            format!(
                "/{}",
                self.stack
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join("/")
            )
        }
    }

    /// The current directory's object id.
    fn cwd_oid(&self) -> &ObjectId {
        self.stack
            .last()
            .map(|(_, oid)| oid)
            .unwrap_or(&self.root_oid)
    }

    /// Handle one command line. Textual results (listings, messages) land in
    /// `out`; `cat` streams into `file_sink` (stdout in the real REPL, a
    /// buffer in tests). Errors are returned so the caller can print them
    /// WITHOUT leaving the REPL.
    pub async fn step<A: SnapshotAccess<Error = CliError> + ?Sized>(
        &mut self,
        access: &mut A,
        line: &str,
        out: &mut String,
        file_sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> Result<ReplOutcome, CliError> {
        let mut parts = line.split_whitespace();
        let Some(cmd) = parts.next() else {
            return Ok(ReplOutcome::Continue);
        };
        let arg1 = parts.next();
        let arg2 = parts.next();
        match cmd {
            "quit" | "exit" | "q" => return Ok(ReplOutcome::Quit),
            "help" | "?" => out.push_str(REPL_HELP),
            "pwd" => {
                out.push_str(&self.pwd());
                out.push('\n');
            }
            "ls" => {
                let manifest = match arg1 {
                    // `ls <dir>` lists without entering.
                    Some(path) => {
                        let comps = self.resolve_repl_path(path)?;
                        walk_to_dir(access, &self.root_oid, &comps).await?.1
                    }
                    None => access.list_dir(self.cwd_oid()).await?,
                };
                out.push_str(&render_manifest(&manifest, OutputFormat::Table)?);
            }
            "cd" => {
                let target = arg1.unwrap_or("");
                if target.is_empty() {
                    self.stack.clear(); // bare `cd` → root, like a shell's ~
                } else {
                    self.cd(access, target).await?;
                }
            }
            "cat" => {
                let Some(path) = arg1 else {
                    out.push_str("usage: cat <file>\n");
                    return Ok(ReplOutcome::Continue);
                };
                let comps = self.resolve_repl_path(path)?;
                let (oid, _entry) = walk_to_file(access, &self.root_oid, &comps, path).await?;
                access.read_file(&oid, file_sink).await?;
            }
            "get" => {
                let Some(path) = arg1 else {
                    out.push_str("usage: get <file> [dest]\n");
                    return Ok(ReplOutcome::Continue);
                };
                let comps = self.resolve_repl_path(path)?;
                let (oid, entry) = walk_to_file(access, &self.root_oid, &comps, path).await?;
                let dest = arg2.map(PathBuf::from).unwrap_or_else(|| {
                    PathBuf::from(comps.last().expect("non-empty file path").clone())
                });
                let written = download_to_file(access, &oid, &entry, path, &dest).await?;
                out.push_str(&format!("wrote {written} bytes to {}\n", dest.display()));
            }
            other => {
                out.push_str(&format!("unknown command {other:?} — try `help`\n"));
            }
        }
        Ok(ReplOutcome::Continue)
    }

    /// Enter a (possibly multi-component) directory path. `..` pops one level
    /// — REPL navigation can go *up*, but never above the root.
    async fn cd<A: SnapshotAccess<Error = CliError> + ?Sized>(
        &mut self,
        access: &mut A,
        path: &str,
    ) -> Result<(), CliError> {
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    // Above the root there is nothing; popping at root is a no-op.
                    self.stack.pop();
                }
                name => {
                    let manifest = access.list_dir(self.cwd_oid()).await?;
                    let entry = manifest
                        .entries
                        .into_iter()
                        .find(|e| e.name == name)
                        .ok_or_else(|| OpsError::PathNotFound {
                            path: name.to_string(),
                        })?;
                    let oid = match entry.kind() {
                        EntryKind::Dir => parse_oid(&entry.obj)?,
                        EntryKind::File | EntryKind::Symlink | EntryKind::Other(_) => {
                            return Err(OpsError::NotADirectory {
                                path: name.to_string(),
                                entry_type: entry.entry_type,
                            }
                            .into());
                        }
                    };
                    self.stack.push((name.to_string(), oid));
                }
            }
        }
        Ok(())
    }

    /// A REPL-relative path → root-relative components (current stack + the
    /// validated relative path). `..` is still refused inside ls/cat/get
    /// arguments — use `cd ..` to navigate up.
    fn resolve_repl_path(&self, path: &str) -> Result<Vec<String>, CliError> {
        let rel = validate_rel_path(path)?;
        let mut comps: Vec<String> = self.stack.iter().map(|(n, _)| n.clone()).collect();
        comps.extend(rel);
        Ok(comps)
    }
}

/// `kubectl kopiur browse <SNAPSHOT>` — the interactive REPL.
pub async fn browse(ctx: &KubeCtx, args: &BrowseArgs) -> Result<CmdOutput, CliError> {
    reject_all_namespaces(ctx, "browse")?;
    let target = super::resolve::resolve(
        ctx,
        &ctx.namespace,
        &args.common.snapshot,
        transport_of(&args.common),
    )
    .await?;
    let mut access = open_transport(ctx, &args.common, &target).await?;
    let root = access.snapshot_root(&target.kopia_snapshot_id).await?;
    let mut state = ReplState::new(root);

    eprintln!(
        "browsing snapshot {} (kopia {}) — read-only; `help` lists commands, `quit` leaves",
        target.snapshot, target.kopia_snapshot_id
    );
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    loop {
        // Prompt on stderr so piped stdout stays clean file/listing data.
        eprint!("kopiur:{}> ", state.pwd());
        let Some(line) = lines
            .next_line()
            .await
            .map_err(|source| CliError::LocalIo {
                what: "reading from stdin".to_string(),
                source,
            })?
        else {
            break; // EOF (ctrl-d)
        };
        let mut out = String::new();
        let mut stdout = tokio::io::stdout();
        match state.step(&mut access, &line, &mut out, &mut stdout).await {
            Ok(ReplOutcome::Continue) => {
                let _ = stdout.flush().await;
                print!("{out}");
                use std::io::Write as _;
                let _ = std::io::stdout().flush();
            }
            Ok(ReplOutcome::Quit) => break,
            // A failed step (bad path, read error) is printed, not fatal.
            Err(e) => eprintln!("error: {e}"),
        }
    }

    // Session lifecycle on exit: end it unless --keep (--local has no session).
    let text = match (&access, args.keep) {
        (Transport::Session(s), false) => {
            super::session::delete_session(ctx, &s.namespace, &s.job_name).await?;
            format!("session {} ended\n", s.job_name)
        }
        (Transport::Session(s), true) => format!(
            "session {} kept warm until its TTL expires; end it with \
             `kubectl kopiur session end {}`\n",
            s.job_name, target.snapshot
        ),
        (Transport::Local(_), _) => String::new(),
    };
    Ok(CmdOutput::ok(text))
}
