//! Partial, in-place restore of selected snapshot paths (#689), with the
//! symlink-safe target preparation it needs.

use kopiur_kopia::{KopiaError, KopiaErrorClass, ReadSession, SnapshotPathKind};
use tracing::info;

use kopiur_mover::error::{KopiaOp, MoverError, RestoreError, Result};
use kopiur_mover::workspec::RestoreOp;

use crate::flow::connect::FlowRoute;
use crate::flow::heal::live_id_for_heal;

/// Partial, in-place restore (#689): restore each selected snapshot-relative
/// path to the same relative location under the target, touching nothing else.
///
/// Every path is PROBED first (`kopia ls <id>/<path>`), so a path absent from
/// the snapshot fails the run before a single byte is written — a typo in one
/// path must not leave the live PVC half-restored. The probe also heals a stale
/// manifest id (kopia rewrites the id on pin): a not-found that is NOT "entry
/// not found" re-resolves the live id from the anchor and probes again.
///
/// A selected FILE is restored into its parent directory, which kopia does not
/// create, so the mover creates it (owned by the mover's uid). A selected
/// DIRECTORY restores its whole subtree; with `enableFileDeletion` kopia's
/// `--delete-extra` prunes only inside that directory.
///
/// Symlinks in the LIVE target are refused, for every selected path, before
/// anything is written ([`check_selected_target`]): a `docs -> /elsewhere` link
/// on the volume would otherwise redirect both the mover's `mkdir` and kopia's
/// writes outside the target PVC — into another mount of the mover pod.
pub(crate) async fn restore_selected_paths<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    snapshot_id: &str,
    paths: &[String],
) -> Result<String> {
    let probe_err = |source| MoverError::Kopia {
        op: KopiaOp::RestorePathProbe,
        source,
    };
    let (snapshot_id, kinds) = match probe_selection(client, snapshot_id, paths).await {
        Ok(kinds) => (snapshot_id.to_string(), kinds),
        Err(e) if e.class() == KopiaErrorClass::NotFound => {
            match live_id_for_heal(client, &op.anchor, snapshot_id, "partial-restore").await {
                Ok(live) => {
                    let kinds = probe_selection(client, &live, paths)
                        .await
                        .map_err(probe_err)?;
                    (live, kinds)
                }
                Err(why) => {
                    return Err(MoverError::SnapshotIdGone {
                        op: KopiaOp::RestorePathProbe,
                        snapshot_id: snapshot_id.to_string(),
                        why,
                        source: e,
                    });
                }
            }
        }
        Err(e) => return Err(probe_err(e)),
    };
    let missing = missing_selection_paths(&kinds);
    if !missing.is_empty() {
        return Err(RestoreError::RestorePathsMissing {
            snapshot_id,
            missing,
        }
        .into());
    }

    // Refuse a symlinked target for ANY path before restoring the first one, so
    // a refusal never leaves the live volume half-restored.
    let root = std::path::Path::new(&op.target_path);
    for (path, _) in &kinds {
        check_selected_target(root, path, TargetPrep::CheckOnly)?;
    }
    let opts = op.restore_options();
    for (path, kind) in &kinds {
        let target = kopiur_kopia::restore_path_target(&op.target_path, path);
        // Re-checked (and missing parents created, never through a symlink)
        // right before each restore, narrowing the window a live workload has
        // to swap a directory for a link.
        check_selected_target(root, path, TargetPrep::CreateParents)?;
        client
            .snapshot_restore_path(&snapshot_id, path, &op.target_path, &opts)
            .await
            .map_err(|source| MoverError::Kopia {
                op: KopiaOp::SnapshotRestore,
                source,
            })?;
        info!(snapshot = %snapshot_id, path = %path, kind = ?kind, target = %target, "restored selected path");
    }
    Ok(snapshot_id)
}

/// Whether [`check_selected_target`] may create missing parent directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetPrep {
    /// Only inspect: report a symlink or non-directory ancestor, create nothing.
    CheckOnly,
    /// Inspect AND create each missing parent directory, one level at a time,
    /// with `mkdir` (which never follows a link) and re-inspect what it made.
    CreateParents,
}

/// Make sure restoring snapshot path `rel` to `<root>/<rel>` can only write
/// INSIDE `root`: no existing ancestor of the target — and not the target
/// itself — may be a symbolic link, and every ancestor must be a directory.
///
/// Walks the components with `symlink_metadata` (lstat, never following a
/// link). With [`TargetPrep::CreateParents`] a missing ancestor is created with
/// a single-level `create_dir` — never `create_dir_all`, which would follow a
/// link planted mid-path — and then inspected again, so a link swapped in by the
/// live workload between the check and the `mkdir` is still caught. `rel` is
/// admission-validated (relative, no `..`), so joining it cannot climb out.
pub(crate) fn check_selected_target(
    root: &std::path::Path,
    rel: &str,
    prep: TargetPrep,
) -> Result<()> {
    let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    let mut cur = root.to_path_buf();
    for (i, segment) in segments.iter().enumerate() {
        cur.push(segment);
        let is_last = i + 1 == segments.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(RestoreError::RestoreTargetSymlink { path: cur }.into());
            }
            Ok(_) if is_last => {}
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(RestoreError::RestoreTargetDir {
                    source: std::io::Error::new(
                        std::io::ErrorKind::NotADirectory,
                        "exists in the target but is not a directory",
                    ),
                    path: cur,
                }
                .into());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // The selected path itself may be absent (it is what the restore
                // writes), and so may its parents until CreateParents makes them.
                if is_last {
                    return Ok(());
                }
                match prep {
                    TargetPrep::CheckOnly => return Ok(()),
                    TargetPrep::CreateParents => create_one_dir(&cur)?,
                }
            }
            Err(source) => return Err(RestoreError::RestoreTargetDir { path: cur, source }.into()),
        }
    }
    Ok(())
}

/// `mkdir` exactly one level and confirm a real directory now stands there (a
/// concurrent `mkdir` by the workload is fine; a concurrent symlink is not).
fn create_one_dir(path: &std::path::Path) -> Result<()> {
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(source) => {
            return Err(RestoreError::RestoreTargetDir {
                path: path.to_path_buf(),
                source,
            }
            .into());
        }
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(RestoreError::RestoreTargetSymlink {
            path: path.to_path_buf(),
        }
        .into()),
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(RestoreError::RestoreTargetDir {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "exists in the target but is not a directory",
            ),
        }
        .into()),
        Err(source) => Err(RestoreError::RestoreTargetDir {
            path: path.to_path_buf(),
            source,
        }
        .into()),
    }
}

/// Probe every selected path in `snapshot_id`, in selection order.
async fn probe_selection<R: FlowRoute>(
    client: &ReadSession<R>,
    snapshot_id: &str,
    paths: &[String],
) -> std::result::Result<Vec<(String, SnapshotPathKind)>, KopiaError> {
    let mut kinds = Vec::with_capacity(paths.len());
    for path in paths {
        kinds.push((
            path.clone(),
            client.snapshot_path_kind(snapshot_id, path).await?,
        ));
    }
    Ok(kinds)
}

/// The selected paths the probe found absent from the snapshot, in selection
/// order. Exhaustive over [`SnapshotPathKind`] so a new kind must decide whether
/// it is restorable.
pub(crate) fn missing_selection_paths(kinds: &[(String, SnapshotPathKind)]) -> Vec<String> {
    kinds
        .iter()
        .filter_map(|(path, kind)| match kind {
            SnapshotPathKind::Missing => Some(path.clone()),
            SnapshotPathKind::Directory | SnapshotPathKind::NonDirectory => None,
        })
        .collect()
}
