//! Restore payloads: [`RestoreOp`], what it selects and where it writes, and
//! the full-vs-partial operation builder and guards.

use serde::{Deserialize, Serialize};

use super::{Operation, RepositoryAccess, SnapshotAnchor, StreamExecSpec};

/// Where a [`RestoreOp`] writes. Resolved from [`RestoreOp::stdout`] by
/// [`restore_output`]; exhaustive for the same reason as [`SnapshotInput`](super::SnapshotInput).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreOutput<'a> {
    /// Write the snapshot's files into the mounted `target_path`.
    Filesystem,
    /// Stream one virtual file into a command's stdin in a workload pod.
    Stream(&'a StreamExecSpec),
}

/// THE resolver for where a restore run puts its bytes.
pub fn restore_output(op: &RestoreOp) -> RestoreOutput<'_> {
    match &op.stdout {
        Some(spec) => RestoreOutput::Stream(spec),
        None => RestoreOutput::Filesystem,
    }
}

/// Which snapshot a restore run targets. Externally tagged (exactly one variant)
/// so a restore is either pre-resolved by the controller or resolved in-Job —
/// never both, and a new variant can't compile until every `match` handles it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RestoreSelection {
    /// A concrete kopia snapshot manifest id the controller already resolved
    /// (from a `snapshotRef` Snapshot CR, or an explicit `identity.snapshotID`).
    /// Self-heals a stale id via [`RestoreOp::anchor`].
    Snapshot(String),
    /// Resolve the snapshot in-Job by listing the repository for an identity and
    /// picking newest/offset/asOf. This is what makes "restore the latest" work
    /// for object stores: in-process listing only works for filesystem repos, so
    /// `fromPolicy`/`identity`-without-id defer the listing to the mover, which
    /// reaches every backend.
    Resolve(RestoreSelector),
}

/// An unresolved restore source: list the repository for this kopia identity and
/// pick a snapshot by `asOf` (point-in-time) then `offset` (0 = latest). Mirrors
/// the `Restore` CRD's `fromPolicy`/`identity` selection so the mover resolves it
/// exactly as the controller's filesystem path used to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreSelector {
    /// The kopia `username` to match.
    pub username: String,
    /// The kopia `hostname` to match.
    pub hostname: String,
    /// The kopia source path to match; absent matches any path for the identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// Restore the newest snapshot at or before this RFC3339 instant (validated at
    /// admission; the mover re-parses defensively).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Which snapshot to pick: 0 = latest, 1 = previous, and so on.
    #[serde(default)]
    pub offset: i64,
    /// What to do when no snapshot matches once the wait window closes: `Fail`
    /// (exit non-zero) or `Continue` (leave the target empty — deploy-or-restore).
    pub on_missing: kopiur_api::restore::OnMissingSnapshot,
    /// Absolute RFC3339 instant to keep re-listing until before applying
    /// `on_missing` — the `waitTimeout` window, anchored by the controller at the
    /// Restore's creation (NOT at Job start), so it matches the `snapshotRef` path
    /// and is stable across pod retries. `None` ⇒ resolve once, no wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_deadline: Option<String>,
}

/// Payload for a restore run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOp {
    /// Which snapshot to restore: a controller-resolved id, or an in-Job selector.
    pub source: RestoreSelection,
    /// Absolute path inside the mover pod to restore into (e.g. `/data`).
    ///
    /// Ignored when `stdout` is set: a stream restore writes to no filesystem at all.
    pub target_path: String,
    /// Present ⇒ restore ONE virtual file out of the snapshot and pipe it into a
    /// command's stdin instead of writing files to `target_path`. Read it through
    /// [`restore_output`]. `#[serde(default)]` so older work-spec JSON still decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<StreamExecSpec>,
    /// Stable identity anchors for the referenced snapshot, used to self-heal a
    /// stale id (kopia rewrites the manifest id on pin) when a
    /// [`RestoreSelection::Snapshot`] restore reports the id not found. Empty ⇒ no
    /// fallback; never set for [`RestoreSelection::Resolve`] (it lists fresh).
    #[serde(default, skip_serializing_if = "SnapshotAnchor::is_empty")]
    pub anchor: SnapshotAnchor,
    /// `--[no-]ignore-permission-errors` (Restore CRD `options`; kopia default
    /// true). `None` lets kopia use its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_permission_errors: Option<bool>,
    /// `--[no-]write-files-atomically` (Restore CRD `options`). `None` lets kopia
    /// use its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_files_atomically: Option<bool>,
    /// `--parallel` (M2 flag sweep). `#[serde(default)]` so old-wire work-spec
    /// JSON (stamped before this field existed) still decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
    /// `--[no-]write-sparse-files` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_sparse_files: Option<bool>,
    /// `--[no-]skip-owners` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_owners: Option<bool>,
    /// `--[no-]skip-permissions` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_permissions: Option<bool>,
    /// `--[no-]skip-times` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_times: Option<bool>,
    /// `--[no-]overwrite-files` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_files: Option<bool>,
    /// `--[no-]overwrite-directories` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_directories: Option<bool>,
    /// `--[no-]overwrite-symlinks` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_symlinks: Option<bool>,
    /// `--[no-]ignore-errors` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_errors: Option<bool>,
    /// `--[no-]skip-existing` (M2 flag sweep).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_existing: Option<bool>,
    /// `--[no-]delete-extra`: mirrors Restore CRD `options.enableFileDeletion`
    /// (`false` by default). Fixes the bug where `enableFileDeletion` was
    /// settable via CRD/CLI/migrate but consumed by nothing — kopia never
    /// received `--delete-extra`, so an "exact mirror" restore was silently
    /// additive.
    #[serde(default)]
    pub delete_extra: bool,
    /// Partial restore (#689): snapshot-root-relative paths to restore, each to
    /// the same relative location under `target_path`. Empty ⇒ restore the whole
    /// snapshot root (the pre-#689 behavior; `#[serde(default)]` keeps older
    /// work-spec JSON decoding to exactly that). Read it through
    /// [`restore_scope`], never by testing emptiness inline. Validated at
    /// admission by `kopiur_api::validate::validate_path_selection`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// The repository CR this restore reads from, with its namespace filled in,
    /// for `status.resolved.repository` when the mover pins the snapshot itself.
    /// `None` from a controller older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<kopiur_api::common::RepositoryRef>,
}

/// How much of the snapshot a filesystem [`RestoreOp`] restores. Resolved from
/// [`RestoreOp::paths`] by [`restore_scope`]; exhaustive so the mover cannot
/// quietly treat a selection as a whole-root restore (or vice versa).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreScope<'a> {
    /// Restore the whole snapshot root into `target_path`.
    WholeRoot,
    /// Restore only these snapshot-relative paths (non-empty).
    Paths(&'a [String]),
}

/// THE constructor for a restore run's operation: [`Operation::PartialRestore`]
/// when the op selects paths, [`Operation::Restore`] otherwise. Never build the
/// variant by hand — this is what keeps a partial restore from ever riding the
/// variant an older mover would execute as a full restore.
pub fn restore_operation(op: RestoreOp) -> Operation {
    if op.paths.is_empty() {
        Operation::Restore(op)
    } else {
        Operation::PartialRestore(op)
    }
}

/// Why a [`Operation::PartialRestore`] payload is malformed, or `None`. A
/// partial restore with no paths would restore everything, and one targeting a
/// stream has no filesystem to place paths in — both must fail, never degrade.
pub fn partial_restore_problem(op: &RestoreOp) -> Option<&'static str> {
    match (restore_scope(op), restore_output(op)) {
        (RestoreScope::WholeRoot, _) => Some(
            "it carries no paths, so it would restore the whole snapshot. This is a controller \
             bug; nothing was restored",
        ),
        (RestoreScope::Paths(_), RestoreOutput::Stream(_)) => Some(
            "it targets a stream (streamExec), which cannot take a path selection. This is a \
             controller bug; nothing was restored",
        ),
        (RestoreScope::Paths(_), RestoreOutput::Filesystem) => None,
    }
}

/// THE resolver for how much of the snapshot a restore run restores.
pub fn restore_scope(op: &RestoreOp) -> RestoreScope<'_> {
    if op.paths.is_empty() {
        RestoreScope::WholeRoot
    } else {
        RestoreScope::Paths(&op.paths)
    }
}

impl RestoreOp {
    /// How a restore — full ([`Operation::Restore`]) or partial
    /// ([`Operation::PartialRestore`]), one payload — opens the repository:
    /// READ-ONLY. A restore only ever reads it (`snapshot list`/`restore`/`ls`/
    /// `show`; pins go to the Kubernetes API, not to kopia), so the controller
    /// mounts a filesystem repository read-only and the mover must connect
    /// `--readonly` to match — or kopia's manifest auto-compaction tries to write
    /// through the read-only mount and fails the restore (see
    /// [`RepositoryAccess`]).
    pub const REPOSITORY_ACCESS: RepositoryAccess = RepositoryAccess::ReadOnly;

    /// Translate the carried restore flags into the kopia client's options.
    /// Every field is mapped explicitly (no `..Default::default()` swallowing a
    /// field silently) — this is the regression guard for the M2 gap-sweep bug
    /// class: plumbing that exists end-to-end but a field never reaches it.
    ///
    /// ```
    /// use kopiur_mover::workspec::{RestoreOp, RestoreSelection};
    ///
    /// let op = RestoreOp {
    ///     source: RestoreSelection::Snapshot("k1".into()),
    ///     stdout: None,
    ///     target_path: "/data".into(),
    ///     anchor: Default::default(),
    ///     ignore_permission_errors: Some(false),
    ///     write_files_atomically: Some(true),
    ///     parallel: Some(4),
    ///     write_sparse_files: Some(true),
    ///     skip_owners: Some(true),
    ///     skip_permissions: Some(false),
    ///     skip_times: Some(true),
    ///     overwrite_files: Some(false),
    ///     overwrite_directories: Some(false),
    ///     overwrite_symlinks: Some(true),
    ///     ignore_errors: Some(false),
    ///     skip_existing: Some(true),
    ///     delete_extra: true,
    ///     paths: vec![],
    ///     repository: None,
    /// };
    /// let opts = op.restore_options();
    /// assert_eq!(opts.ignore_permission_errors, Some(false));
    /// assert_eq!(opts.write_files_atomically, Some(true));
    /// assert_eq!(opts.parallel, Some(4));
    /// assert_eq!(opts.delete_extra, Some(true));
    /// ```
    pub fn restore_options(&self) -> kopiur_kopia::RestoreOptions {
        kopiur_kopia::RestoreOptions {
            ignore_permission_errors: self.ignore_permission_errors,
            write_files_atomically: self.write_files_atomically,
            parallel: self.parallel,
            write_sparse_files: self.write_sparse_files,
            skip_owners: self.skip_owners,
            skip_permissions: self.skip_permissions,
            skip_times: self.skip_times,
            overwrite_files: self.overwrite_files,
            overwrite_directories: self.overwrite_directories,
            overwrite_symlinks: self.overwrite_symlinks,
            ignore_errors: self.ignore_errors,
            skip_existing: self.skip_existing,
            // `enableFileDeletion` stays a plain bool at the CRD/work-spec layer
            // (no tri-state is exposed); `false` omits the flag entirely, exactly
            // reproducing today's (additive) argv.
            delete_extra: self.delete_extra.then_some(true),
        }
    }
}
