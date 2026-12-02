//! `Restore.spec.options` / `spec.selection` — kopia restore behavior and
//! partial-restore path selection.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// kopia restore behavior knobs (M2 flag sweep). Every `Option` field's `None`
/// reproduces kopia's own default — an all-`None`, `enableFileDeletion: false`
/// instance yields the exact same `restore_args` argv produced before these
/// fields existed. The tri-state booleans map to kopia's `--[no-]flag` grammar
/// (`Some(true)` → `--flag`, `Some(false)` → `--no-flag`, `None` → omit).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOptions {
    /// Delete files in the target that are not present in the snapshot (exact mirror); off by default.
    /// Wired to kopia's `--[no-]delete-extra` (previously a silent no-op — see issue #216 gap sweep).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enable_file_deletion: bool,
    /// Continue past permission errors during restore (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_permission_errors: Option<bool>,
    /// Write files atomically via a temp file + rename (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_files_atomically: Option<bool>,
    /// `--parallel`: restore parallelism (kopia default `8`; `1` disables parallelism).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
    /// `--[no-]write-sparse-files`: attempt to write files sparsely, allocating the
    /// minimum disk space needed (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_sparse_files: Option<bool>,
    /// `--[no-]skip-owners`: skip restoring file owners (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_owners: Option<bool>,
    /// `--[no-]skip-permissions`: skip restoring file permissions (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_permissions: Option<bool>,
    /// `--[no-]skip-times`: skip restoring file modification times (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_times: Option<bool>,
    /// `--[no-]overwrite-files`: overwrite existing files in the target (kopia default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_files: Option<bool>,
    /// `--[no-]overwrite-directories`: overwrite existing directories in the target
    /// (kopia default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_directories: Option<bool>,
    /// `--[no-]overwrite-symlinks`: overwrite existing symlinks in the target
    /// (kopia default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_symlinks: Option<bool>,
    /// `--[no-]ignore-errors`: ignore all restore errors and continue (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_errors: Option<bool>,
    /// `--[no-]skip-existing`: skip files/symlinks that already exist in the target
    /// (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_existing: Option<bool>,
}

/// Which paths of the snapshot to restore (a partial restore).
///
/// Each path is relative to the snapshot root and is written to the SAME
/// relative location under the target: `docs/report.odt` restores to
/// `<target>/docs/report.odt`, and `music/album` restores that whole directory
/// tree to `<target>/music/album`. Nothing outside the selected paths is
/// read or written — sibling files in the target are left exactly as they are.
///
/// Every path must exist in the snapshot: a path that does not fails the whole
/// `Restore` before ANY data is written, naming the missing path(s).
///
/// Combined with `options.enableFileDeletion: true`, deletion is scoped to each
/// selected DIRECTORY: files under `<target>/<path>` that are absent from the
/// snapshot's `<path>` are deleted; nothing outside a selected path is ever
/// deleted. A selected file is simply overwritten.
///
/// A symbolic link in the live target on the way to a selected path (e.g.
/// `docs -> /elsewhere` when `docs/report.odt` is selected) fails the restore
/// before anything is written, since writing through it could land outside the
/// target volume.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PathSelection {
    /// Snapshot-root-relative paths to restore (files or directories), e.g.
    /// `docs/report.odt` or `music/album`. Relative, `/`-separated, normalized:
    /// no leading `/`, no `.` or `..` segments, no empty segments (`a//b`), no
    /// trailing `/`. At most 64 paths and 16 KiB in total, no duplicates, and no
    /// path inside another selected path (selecting `docs` already restores
    /// `docs/report.odt`).
    #[schemars(length(min = 1, max = 64), inner(length(min = 1, max = 4096)))]
    pub paths: Vec<String>,
}
