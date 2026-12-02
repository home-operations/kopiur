//! Work-spec / server-spec loading failures: the mover could not find, read, or
//! parse the JSON spec that tells it what to do.

use std::path::PathBuf;

/// The mover could not obtain its spec (the run-once [`MoverWorkSpec`](crate::workspec::MoverWorkSpec)
/// or the `serve` entrypoint's `ServerWorkSpec`). Wrapped transparently by
/// [`MoverError::Spec`](super::MoverError::Spec), so the message is exactly the
/// variant's own.
#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    /// No work spec was provided at all.
    #[error(
        "no work spec. Fix: set {} (inline JSON) or {} (a file path), or pass a path as the \
         first arg",
        crate::env::WORK_SPEC,
        crate::env::WORK_SPEC_PATH
    )]
    WorkSpecPathMissing,

    /// The work-spec file could not be read.
    #[error(
        "could not read the work spec at {}: {source}. Fix: check the path, or set {} to \
         pass it inline",
        .path.display(),
        crate::env::WORK_SPEC
    )]
    WorkSpecRead {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// The work-spec file is not valid `MoverWorkSpec` JSON.
    #[error(
        "could not parse the work spec at {}: {source}. The controller and mover versions \
         likely differ. Fix: run the same kopiur version for both",
        .path.display()
    )]
    WorkSpecParse {
        /// The path holding the malformed spec.
        path: PathBuf,
        /// The underlying JSON error.
        #[source]
        source: serde_json::Error,
    },

    /// No server work-spec path was provided to the `serve` entrypoint.
    #[error(
        "no server spec path: pass it after `serve` or set {}",
        crate::env::SERVER_SPEC_PATH
    )]
    ServerSpecPathMissing,

    /// The server work-spec file could not be read.
    #[error(
        "could not read the server spec at {}: {source}. Fix: check the Deployment's \
         ConfigMap volume mount and {}",
        .path.display(),
        crate::env::SERVER_SPEC_PATH
    )]
    ServerSpecRead {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// The server work-spec file is not valid `ServerWorkSpec` JSON.
    #[error(
        "could not parse the server spec at {}: {source}. The controller and mover versions \
         likely differ. Fix: run the same kopiur version for both",
        .path.display()
    )]
    ServerSpecParse {
        /// The path holding the malformed spec.
        path: PathBuf,
        /// The underlying JSON error.
        #[source]
        source: serde_json::Error,
    },
}
