//! [`UnopenableRepository`]: a repository a browse session cannot open.

use kopiur_mover::repo_meta::ConnectError;

/// Why the snapshot's repository cannot be opened for a session.
#[derive(Debug, thiserror::Error)]
pub enum UnopenableRepository {
    /// Its spec reads fine, but no session can be started from it: the CA bundle of
    /// its kopia server is unusable.
    #[error(transparent)]
    Connect(#[from] ConnectError),
    /// Its spec does not say how to open it.
    #[error("repository {repository:?} cannot be opened: {source}")]
    Spec {
        /// The repository's name.
        repository: String,
        /// What is wrong with the spec, and the fix.
        #[source]
        source: kopiur_api::RouteError,
    },
}
