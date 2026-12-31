//! [`UnopenableRepository`]: a repository a browse session cannot open.

use kopiur_mover::repo_meta::KopiaServerUnsupported;

/// Why the snapshot's repository cannot be opened for a session.
#[derive(Debug, thiserror::Error)]
pub enum UnopenableRepository {
    /// It is behind a kopia server, which a session cannot log in to yet.
    #[error(transparent)]
    KopiaServer(#[from] KopiaServerUnsupported),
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
