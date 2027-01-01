//! Restore failures raised by the mover itself (not by kopia): selector
//! resolution, partial-restore (#689) validation, and restore-target preparation.

/// A restore the mover refused or could not resolve before (or instead of)
/// handing it to kopia. Wrapped transparently by
/// [`MoverError::Restore`](super::MoverError::Restore), so the message is
/// exactly the variant's own.
#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    /// An object-store restore selector matched NO snapshot once the wait window
    /// closed and `onMissingSnapshot: Fail` was in effect. Terminal (a Failed
    /// Restore never retries); the fix is to create the snapshot, widen
    /// `source.asOf`/`offset`, or choose `Continue` to come up empty.
    #[error(
        "no snapshot matched the restore source ({identity}) within the wait window. Fix: \
         create the snapshot, widen source.asOf/offset, or set onMissingSnapshot: Continue"
    )]
    RestoreNoSnapshot {
        /// The kopia identity the listing keyed on (`user@host:path`).
        identity: String,
    },

    /// [`Self::RestoreNoSnapshot`] through a kopia server, which leaves out of a listing
    /// what the login may not see. Begins the same, because the controller recognizes the
    /// outcome by that.
    #[error(
        "no snapshot matched the restore source ({identity}) within the wait window. There may \
         be none, or the kopia server hides it from this login. Fix: create the snapshot, widen \
         source.asOf/offset, or on the server allow this login to read the snapshots of this \
         identity. onMissingSnapshot: Continue would leave the target empty in both cases"
    )]
    RestoreNoVisibleSnapshot {
        /// The kopia identity the listing keyed on (`user@host:path`).
        identity: String,
    },

    /// A partial restore (#689) selected path(s) that do not exist in the
    /// snapshot. Raised by the pre-restore probe, so NOTHING was written to the
    /// target. Terminal: the same snapshot will never grow the path.
    #[error(
        "partial restore: {} selected path(s) not found in snapshot {snapshot_id}: {}. Nothing \
         was restored. Fix: correct spec.selection.paths (relative to the snapshot root — \
         browse the snapshot to check the exact names), or restore from a snapshot taken \
         while the path existed",
        missing.len(),
        missing.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>().join(", ")
    )]
    RestorePathsMissing {
        /// The snapshot that was probed.
        snapshot_id: String,
        /// The selected paths absent from it, in selection order.
        missing: Vec<String>,
    },

    /// A `partialRestore` work spec is malformed (no paths, or a stream
    /// target). Raised before anything is written so it can never degrade into
    /// a whole-root restore of a live volume.
    #[error("partial restore refused: {reason}")]
    PartialRestoreInvalid {
        /// What is wrong with the work spec.
        reason: &'static str,
    },

    /// A partial restore could not create the parent directory of a selected
    /// FILE inside the target (kopia restores a file only into an existing
    /// directory).
    #[error(
        "partial restore: could not create directory {} in the restore target: {source}. Fix: \
         make the target PVC writable by the mover (mover.securityContext / \
         inheritSecurityContextFrom), or restore the parent directory instead of the file",
        path.display()
    )]
    RestoreTargetDir {
        /// The directory that could not be created.
        path: std::path::PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// A partial restore (#689) found a symbolic link on the way to a selected
    /// path in the live target. Writing through it could land outside the
    /// target volume (into another mount of the mover pod), so the run is
    /// refused before anything is written.
    #[error(
        "partial restore refused: {} in the restore target is a symbolic link, so restoring \
         the selected path through it could write outside the target volume. Nothing was \
         restored. Fix: replace the link with a real directory in the PVC, or restore into a \
         new PVC (target.pvc) and copy the files across",
        path.display()
    )]
    RestoreTargetSymlink {
        /// The symlinked path inside the target.
        path: std::path::PathBuf,
    },

    /// A restore selector's `asOf` was not a valid RFC3339 timestamp. The webhook
    /// validates this at admission, so this is the defensive in-Job path.
    #[error("restore source asOf {as_of:?} is not an RFC3339 timestamp: {message}")]
    RestoreAsOfInvalid {
        /// The offending value.
        as_of: String,
        /// The parse error text.
        message: String,
    },
}
