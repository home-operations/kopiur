//! Restore verbs: whole-snapshot and partial (per-path) restores, the
//! snapshot-path probe a partial restore runs first, and their argv builders.

use super::connected::{ReadSession, Route};
use super::push_tristate;
use crate::error::KopiaError;

/// Options for `kopia restore` / `kopia snapshot restore`. The tri-state
/// booleans map to kopia's `--[no-]flag` form: `Some(true)` → `--flag`,
/// `Some(false)` → `--no-flag`, `None` → omit (kopia default). M2 flag sweep
/// (issue #216 gap analysis) added everything below `overwrite_files`; all of
/// them, plus `delete_extra`, were previously either absent or dormant (the
/// mover's `RestoreOp::restore_options()` dropped them via `..Default::default()`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreOptions {
    /// `--[no-]ignore-permission-errors` (kopia default: true).
    pub ignore_permission_errors: Option<bool>,
    /// `--[no-]write-files-atomically`.
    pub write_files_atomically: Option<bool>,
    /// `--[no-]overwrite-files` (kopia default: true).
    pub overwrite_files: Option<bool>,
    /// `--[no-]overwrite-directories` (kopia default: true).
    pub overwrite_directories: Option<bool>,
    /// `--[no-]overwrite-symlinks` (kopia default: true).
    pub overwrite_symlinks: Option<bool>,
    /// `--[no-]write-sparse-files` (kopia default: false).
    pub write_sparse_files: Option<bool>,
    /// `--[no-]skip-owners` (kopia default: false).
    pub skip_owners: Option<bool>,
    /// `--[no-]skip-permissions` (kopia default: false).
    pub skip_permissions: Option<bool>,
    /// `--[no-]skip-times` (kopia default: false).
    pub skip_times: Option<bool>,
    /// `--[no-]ignore-errors` (kopia default: false).
    pub ignore_errors: Option<bool>,
    /// `--[no-]skip-existing`: skip files/symlinks that already exist in the
    /// target (kopia default: false). A genuine kingpin tri-state, not a
    /// presence-only flag — widened from a bare `bool`.
    pub skip_existing: Option<bool>,
    /// `--[no-]delete-extra`: delete files/directories/symlinks present in the
    /// restore path but absent from the snapshot (kopia default: false). Backs
    /// `Restore.spec.options.enableFileDeletion`, which was previously a silent
    /// no-op — this struct had no field for it at all.
    pub delete_extra: Option<bool>,
    /// `--parallel`: restore parallelism (1 disables).
    pub parallel: Option<u32>,
}

/// What a snapshot-relative path names inside a snapshot, as probed by
/// [`ReadSession::snapshot_path_kind`] before a partial restore (#689).
///
/// Exhaustive by design: a partial restore must refuse to run when a selected
/// path is [`SnapshotPathKind::Missing`] instead of silently restoring nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotPathKind {
    /// A directory: restoring it restores its whole subtree.
    Directory,
    /// A file or symlink (anything kopia does not list as a directory).
    NonDirectory,
    /// No entry by that name exists in the snapshot.
    Missing,
}

impl<R: Route> ReadSession<R> {
    /// Restore a snapshot's contents to a target directory with kopia's default
    /// options. kopia's `snapshot restore` does not emit JSON; success is exit
    /// code 0.
    pub async fn snapshot_restore(&self, id: &str, target_dir: &str) -> Result<(), KopiaError> {
        self.snapshot_restore_with(id, target_dir, &RestoreOptions::default())
            .await
    }

    /// Restore a snapshot honoring the operator's [`RestoreOptions`]
    /// (`enableFileDeletion`, `ignorePermissionErrors`, `writeFilesAtomically`,
    /// …). Success is exit code 0.
    pub async fn snapshot_restore_with(
        &self,
        id: &str,
        target_dir: &str,
        opts: &RestoreOptions,
    ) -> Result<(), KopiaError> {
        let args = restore_args(id, target_dir, opts);
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Restore ONE snapshot-relative path (`rel_path`, a file or a directory) to
    /// the same relative location under `target_root`:
    /// `kopia snapshot restore <id>/<rel_path> <target_root>/<rel_path>` (#689).
    ///
    /// kopia resolves the `<manifest id>/<path>` form itself and handles files
    /// and directories alike. Two behaviors the caller must know, both verified
    /// against kopia 0.23.1 by `crates/kopia/tests/integration_roundtrip/`:
    ///
    /// - a DIRECTORY restore creates any missing parent directories, but a FILE
    ///   restore does not (`open …: no such file or directory`) — so the caller
    ///   creates `<target_root>/<parent of rel_path>` first;
    /// - `delete_extra` prunes only inside `<target_root>/<rel_path>`; nothing
    ///   outside the selected path is touched.
    ///
    /// `rel_path` must already be validated (relative, normalized, no `..`) —
    /// `kopiur_api::validate::validate_path_selection` does that at admission.
    pub async fn snapshot_restore_path(
        &self,
        id: &str,
        rel_path: &str,
        target_root: &str,
        opts: &RestoreOptions,
    ) -> Result<(), KopiaError> {
        let args = restore_path_args(id, rel_path, target_root, opts);
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Probe what `rel_path` names inside snapshot `id` without restoring it
    /// (`kopia ls <id>/<rel_path>`), so a partial restore can fail BEFORE writing
    /// anything when a selected path does not exist.
    ///
    /// kopia's `ls` succeeds for a directory, refuses a file with "is not a
    /// directory object", and reports a missing entry as "error reading
    /// directory: entry not found" — [`classify_snapshot_path_probe`] maps those
    /// three. Anything else (a stale/unknown snapshot id, an unreachable
    /// repository) stays an error for the caller to handle.
    pub async fn snapshot_path_kind(
        &self,
        id: &str,
        rel_path: &str,
    ) -> Result<SnapshotPathKind, KopiaError> {
        let args = vec!["ls".to_string(), snapshot_subpath(id, rel_path)];
        match self.runner().run_ok(&args).await {
            Ok(_) => Ok(SnapshotPathKind::Directory),
            Err(e) => classify_snapshot_path_probe(e),
        }
    }
}

/// Build the args for `kopia snapshot restore <id> <target>` plus options. Pure
/// so it is unit-testable without spawning kopia. Every `--[no-]flag` form here
/// was smoke-tested against the pinned kopia 0.23.1 (`kopia snapshot restore
/// --help`); the real-kopia integration test in
/// `crates/kopia/tests/integration_roundtrip/` is the permanent guard that
/// kopia actually accepts them, not just that the argv shape looks right.
pub(super) fn restore_args(id: &str, target_dir: &str, opts: &RestoreOptions) -> Vec<String> {
    let mut args = vec![
        "snapshot".into(),
        "restore".into(),
        id.to_string(),
        target_dir.to_string(),
    ];
    push_tristate(
        &mut args,
        "ignore-permission-errors",
        opts.ignore_permission_errors,
    );
    push_tristate(
        &mut args,
        "write-files-atomically",
        opts.write_files_atomically,
    );
    push_tristate(&mut args, "overwrite-files", opts.overwrite_files);
    push_tristate(
        &mut args,
        "overwrite-directories",
        opts.overwrite_directories,
    );
    push_tristate(&mut args, "overwrite-symlinks", opts.overwrite_symlinks);
    push_tristate(&mut args, "write-sparse-files", opts.write_sparse_files);
    push_tristate(&mut args, "skip-owners", opts.skip_owners);
    push_tristate(&mut args, "skip-permissions", opts.skip_permissions);
    push_tristate(&mut args, "skip-times", opts.skip_times);
    push_tristate(&mut args, "ignore-errors", opts.ignore_errors);
    push_tristate(&mut args, "skip-existing", opts.skip_existing);
    push_tristate(&mut args, "delete-extra", opts.delete_extra);
    if let Some(p) = opts.parallel {
        args.push("--parallel".into());
        args.push(p.to_string());
    }
    args
}

/// `<id>/<rel_path>`: kopia's sub-path source form for `snapshot restore` /
/// `ls`. Accepts a snapshot MANIFEST id (unlike `kopia show`, which needs the
/// root object id). A leading/trailing `/` on `rel_path` is tolerated.
fn snapshot_subpath(id: &str, rel_path: &str) -> String {
    format!("{id}/{}", rel_path.trim_matches('/'))
}

/// `<target_root>/<rel_path>`: where a partial restore writes one selected path —
/// the SAME relative location it had under the snapshot root.
pub fn restore_path_target(target_root: &str, rel_path: &str) -> String {
    format!(
        "{}/{}",
        target_root.trim_end_matches('/'),
        rel_path.trim_matches('/')
    )
}

/// Args for restoring one selected path (#689): the whole-root
/// [`restore_args`] shape with `<id>/<rel>` as the source and
/// `<target_root>/<rel>` as the target, so every restore flag applies
/// identically to a partial restore.
pub(super) fn restore_path_args(
    id: &str,
    rel_path: &str,
    target_root: &str,
    opts: &RestoreOptions,
) -> Vec<String> {
    restore_args(
        &snapshot_subpath(id, rel_path),
        &restore_path_target(target_root, rel_path),
        opts,
    )
}

/// Map a failed `kopia ls <id>/<path>` onto a [`SnapshotPathKind`], or hand the
/// error back when it is not one of the two "the snapshot resolved, here is
/// what the entry is" outcomes. Pure so the stderr contract is unit-tested.
///
/// The phrasings are kopia 0.23.1's (pinned; re-verified by the real-kopia
/// integration test): a file is "… is not a directory object", a missing entry
/// is "… error reading directory: entry not found". A STALE or unknown manifest
/// id reads differently ("entry not found \"x\": parent is not a directory")
/// and deliberately stays an error so the mover can self-heal the id.
pub(super) fn classify_snapshot_path_probe(
    err: KopiaError,
) -> Result<SnapshotPathKind, KopiaError> {
    match &err {
        KopiaError::NonZeroExit { stderr_tail, .. }
            if stderr_tail.contains("is not a directory object") =>
        {
            Ok(SnapshotPathKind::NonDirectory)
        }
        KopiaError::NonZeroExit { stderr_tail, .. }
            if stderr_tail.contains("error reading directory: entry not found") =>
        {
            Ok(SnapshotPathKind::Missing)
        }
        _ => Err(err),
    }
}
