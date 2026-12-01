//! `gen-ui-types` — export the `kopiur-ui-model` wire types to TypeScript.
//!
//! `ts-rs` writes the files itself rather than returning their content, so the
//! [`crate::artifact::Artifact`] write/check machinery every other subcommand
//! shares does not apply here. This subcommand exports into a scratch directory
//! under `target/` and then either syncs it into the tree (`gen`) or reports the
//! difference (`--check`). One source of truth: the Rust types.
//!
//! # Two rules that are easy to get wrong
//!
//! **A stale file is drift too.** `run(false)` deletes any `*.ts` in
//! [`UI_TYPES_DIR`] the export no longer produces, so deleting a wire type in
//! Rust removes its TypeScript instead of leaving a file the SPA can still
//! import. The sweep is deliberately confined to that one directory and to
//! `*.ts` files directly inside it: `ts-rs` emits no barrel, so the SPA's
//! `src/api/types.ts` re-export file is hand-maintained and lives *outside*
//! `src/api/types/` precisely so this sweep can never reach it.
//!
//! **Generated output is normalized before it is written.** `ts-rs` emits lines
//! with trailing whitespace, and the repo's `.editorconfig` sets
//! `trim_trailing_whitespace = true` — so a byte-exact gate over raw `ts-rs`
//! output would go red the first time any editor saved one of these files.
//! Rather than carve an `.editorconfig` exemption for the directory (which only
//! binds editorconfig-aware tools, and holes the invariant the rest of the repo
//! keeps), [`normalize`] strips trailing whitespace at generation time. The
//! checked-in tree therefore already satisfies the repo's own whitespace rule,
//! trimming it is a no-op, and the drift comparison stays a plain byte compare.
//!
//! # The gate is flat, and says so out loud
//!
//! `list_ts` does one non-recursive `read_dir`, so only `*.ts` files directly
//! inside [`UI_TYPES_DIR`] are compared or swept. `export_all` is flat today (a
//! single `Config::with_out_dir`), but a future `#[ts(export_to = "sub/…")]`
//! would land outside the gate's reach and drift undetected. Rather than leave
//! that as an incidental property, [`export_to`] fails if the export ever
//! produces a subdirectory.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result};

use crate::paths::workspace_root;

/// Directory the SPA's generated types live in, relative to the repo root.
pub const UI_TYPES_DIR: &str = "crates/ui/web/src/api/types";

/// The SPA's hand-maintained re-export barrel, relative to the repo root.
///
/// Deliberately a *sibling* of [`UI_TYPES_DIR`] rather than an `index.ts` inside
/// it: the stale-file sweep owns everything in that directory, and `ts-rs` emits
/// no barrel of its own, so one placed inside would be deleted on the next
/// regeneration.
pub const UI_TYPES_BARREL: &str = "crates/ui/web/src/api/types.ts";

/// The fix hint printed next to every reported difference.
const FIX_HINT: &str = "run `mise run gen` (or `cargo xtask gen-ui-types`) and commit the result";

/// Hands out a directory name no other caller can be using.
///
/// The PID separates processes — two `cargo xtask` runs, or two `cargo test`
/// runs from two worktrees on the same box. The counter separates callers
/// *within* one process, which the PID alone cannot: several tests in one
/// multi-threaded test binary share a PID, and [`Scratch::new`] opens with
/// `remove_dir_all`, so a shared name would have them deleting each other's
/// fixtures mid-run.
static SCRATCH_SEQ: AtomicU32 = AtomicU32::new(0);

/// A scratch directory that removes itself when it goes out of scope.
///
/// Hand-rolled rather than pulling in `tempfile`: a handful of lines beats a new
/// dependency, and keeping it under `target/` — never the shared, possibly
/// another user's `/tmp` — means a killed process leaves its debris somewhere
/// `cargo clean` already sweeps.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Scratch {
    /// Create an empty scratch directory under `target/xtask/`, keyed by
    /// `label`, this process's PID and a per-process counter. See
    /// [`SCRATCH_SEQ`] for why both keys are needed.
    fn new(label: &str) -> Result<Self> {
        let dir = workspace_root().join("target").join("xtask").join(format!(
            "{label}-{}-{}",
            std::process::id(),
            SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating scratch directory {}", dir.display()))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

/// Strip trailing horizontal whitespace from every line and end with exactly
/// one newline. See the module docs for why this happens at generation time.
///
/// ```
/// # use xtask::ui_types::normalize;
/// assert_eq!(normalize("type A = {   \n  b: string;\t\n}"), "type A = {\n  b: string;\n}\n");
/// assert_eq!(normalize(""), "");
/// ```
pub fn normalize(src: &str) -> String {
    if src.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        out.push_str(line.trim_end_matches([' ', '\t']));
        out.push('\n');
    }
    out
}

/// The set of `*.ts` file names directly inside `dir`.
///
/// A directory that does not exist yet is an empty set, not an error: that is
/// the very first `gen-ui-types` run, before anything has been checked in.
fn list_ts(dir: &Path) -> Result<BTreeSet<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("reading an entry of {}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".ts") && entry.path().is_file() {
            names.insert(name);
        }
    }
    Ok(names)
}

/// Read `dir/name` when the listing says it is there.
///
/// `present` comes from [`list_ts`], so `Ok(None)` means genuinely absent and an
/// unreadable file becomes an `Err` naming the path. Swallowing that error into
/// `None` would report a permission problem as `missing:` and send the reader
/// off to regenerate a file that is actually there.
fn read_listed(dir: &Path, name: &str, present: bool) -> Result<Option<Vec<u8>>> {
    if !present {
        return Ok(None);
    }
    let path = dir.join(name);
    let body = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(body))
}

/// Describe how one file differs between the two trees, or `None` if it matches.
fn diff_one(name: &str, exported: Option<&[u8]>, checked_in: Option<&[u8]>) -> Option<String> {
    match (exported, checked_in) {
        (Some(a), Some(b)) if a == b => None,
        (Some(_), Some(_)) => Some(format!("changed: {name} differs from the generated export")),
        (Some(_), None) => Some(format!(
            "missing: {name} is exported but absent from {UI_TYPES_DIR}"
        )),
        (None, Some(_)) => Some(format!(
            "stale:   {name} is in {UI_TYPES_DIR} but no longer exported"
        )),
        (None, None) => None,
    }
}

/// Compare an exported tree against the checked-in one, returning one
/// human-readable line per difference (missing, extra, or changed file).
pub fn compare_trees(exported: &Path, checked_in: &Path) -> Result<Vec<String>> {
    let (fresh, existing) = (list_ts(exported)?, list_ts(checked_in)?);
    let mut drift = Vec::new();
    for name in fresh.union(&existing) {
        let left = read_listed(exported, name, fresh.contains(name))?;
        let right = read_listed(checked_in, name, existing.contains(name))?;
        if let Some(line) = diff_one(name, left.as_deref(), right.as_deref()) {
            drift.push(line);
        }
    }
    Ok(drift)
}

/// Fail if the export nested anything, because the gate cannot see inside.
///
/// [`list_ts`] is a single non-recursive `read_dir`, so a `.ts` under a
/// subdirectory would be neither compared nor swept — it would drift silently.
/// A loud failure here is the difference between "unsupported" and "quietly
/// broken" the day someone adds `#[ts(export_to = "sub/…")]`.
fn reject_nested_output(dir: &Path) -> Result<()> {
    let entries = std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("reading an entry of {}", dir.display()))?;
        if entry.path().is_dir() {
            anyhow::bail!(
                "the ts-rs export produced a subdirectory ({}), but the drift gate is flat: \
                 only `*.ts` directly inside {UI_TYPES_DIR} is compared or swept, so nested \
                 output would never be checked. Drop the `#[ts(export_to = \"…/…\")]` that \
                 created it, or teach `list_ts` and `sync_tree` to recurse.",
                entry.file_name().to_string_lossy()
            );
        }
    }
    Ok(())
}

/// Export every wire type into `dir` and normalize what `ts-rs` wrote.
pub fn export_to(dir: &Path) -> Result<()> {
    kopiur_ui_model::export_all(dir).with_context(|| {
        format!(
            "exporting kopiur-ui-model TypeScript into {}",
            dir.display()
        )
    })?;
    reject_nested_output(dir)?;
    for name in list_ts(dir)? {
        let path = dir.join(&name);
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let normalized = normalize(&raw);
        if normalized != raw {
            std::fs::write(&path, &normalized)
                .with_context(|| format!("normalizing {}", path.display()))?;
        }
    }
    Ok(())
}

/// Mirror `exported` into `target`, deleting `*.ts` the export no longer
/// produces. Returns `(written, deleted)`.
fn sync_tree(exported: &Path, target: &Path) -> Result<(usize, usize)> {
    std::fs::create_dir_all(target).with_context(|| format!("creating {}", target.display()))?;
    let (fresh, existing) = (list_ts(exported)?, list_ts(target)?);
    let mut written = 0usize;
    for name in &fresh {
        let (src, dst) = (exported.join(name), target.join(name));
        let content = std::fs::read(&src).with_context(|| format!("reading {}", src.display()))?;
        if std::fs::read(&dst).ok().as_deref() == Some(content.as_slice()) {
            continue;
        }
        std::fs::write(&dst, &content).with_context(|| format!("writing {}", dst.display()))?;
        written += 1;
    }
    let mut deleted = 0usize;
    for name in existing.difference(&fresh) {
        let path = target.join(name);
        std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        println!("removed stale {}", path.display());
        deleted += 1;
    }
    Ok((written, deleted))
}

/// Export into a scratch directory, then write the tree or report its drift.
///
/// Returns the process exit code to use — `0` on success, `1` when `--check`
/// found any difference — matching [`crate::run`]'s contract.
pub fn run(check: bool) -> Result<i32> {
    let scratch = Scratch::new("ui-types")?;
    export_to(scratch.path())?;
    let target = workspace_root().join(UI_TYPES_DIR);

    if !check {
        let (written, deleted) = sync_tree(scratch.path(), &target)?;
        println!(
            "gen-ui-types: {} up to date ({written} written, {deleted} removed)",
            target.display()
        );
        return Ok(0);
    }

    let drift = compare_trees(scratch.path(), &target)?;
    if drift.is_empty() {
        println!(
            "gen-ui-types --check: OK (no drift, {} files)",
            list_ts(&target)?.len()
        );
        return Ok(0);
    }
    eprintln!("gen-ui-types --check: DRIFT detected in {UI_TYPES_DIR}");
    for line in &drift {
        eprintln!("  {line}");
    }
    eprintln!("  fix: {FIX_HINT}");
    Ok(1)
}

#[cfg(test)]
mod tests;
