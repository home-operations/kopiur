//! Repository-verification failures raised by the mover itself: no snapshot to
//! verify, an unwritable deep-verify scratch path, and the user's `successExpr`.

use std::path::PathBuf;

/// A verification run the mover failed outside a kopia invocation. Wrapped
/// transparently by [`MoverError::Verify`](super::MoverError::Verify), so the
/// message is exactly the variant's own.
#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    /// Verification found no snapshot for this source path's identity — raised
    /// by both tiers: the quick tier when `kopia snapshot verify --sources`
    /// matches zero manifests (kopia exits 0 for that, so this is what turns
    /// it into a failure rather than a false pass), and the deep tier when
    /// there is no snapshot to scratch-restore.
    #[error(
        "verification found no snapshot for source path {source_path:?}: the repository has \
         no snapshot for this identity yet. Run a backup first"
    )]
    VerifyNoSnapshot {
        /// The identity source path the lookup keyed on.
        source_path: String,
    },

    /// [`Self::VerifyNoSnapshot`] through a kopia server, which leaves out of a listing
    /// what the login may not see.
    #[error(
        "verification found no snapshot for source path {source_path:?}: there is none yet, or \
         the kopia server hides it from this login. Fix: run a backup; if there was one, on the \
         server allow this login to read the snapshots of this identity"
    )]
    VerifyNoVisibleSnapshot {
        /// The identity source path the lookup keyed on.
        source_path: String,
    },

    /// The deep-verify scratch path is not writable by the mover, so the
    /// scratch-restore would fail with a cryptic kopia `mkdir` error. Caught by a
    /// preflight probe before kopia runs (the non-root mover cannot create a dir
    /// under root-owned `/` unless a writable volume is mounted at the path).
    #[error(
        "deep verify scratch path {} is not writable (uid {uid}): {source}. Fix: set \
         verification.deep.capacity (or moverDefaults.scratch.capacity) for a sized volume, or \
         leave both unset to use an emptyDir",
        .path.display()
    )]
    ScratchNotWritable {
        /// The scratch path that could not be written ([`crate::jobs::DEEP_SCRATCH_PATH`]).
        path: PathBuf,
        /// The mover's UID (for the message; the hardened non-root default unless overridden).
        uid: i64,
        /// The underlying IO error from the writability probe.
        #[source]
        source: std::io::Error,
    },

    /// The user's verification `successExpr` evaluated to `false`.
    #[error("verification successExpr evaluated false: {expr:?}")]
    SuccessExprFalse {
        /// The CEL expression that rejected the run.
        expr: String,
    },

    /// The verification `successExpr` could not be evaluated at all.
    #[error("verification successExpr failed to evaluate: {source}")]
    SuccessExprEval {
        /// The evaluation error (bad expression / non-bool result).
        #[source]
        source: kopiur_api::ValidationError,
    },
}
