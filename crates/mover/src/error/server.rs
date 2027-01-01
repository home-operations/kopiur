//! Failures of a run against a repository behind a kopia server that the mover
//! decides itself, before or instead of asking kopia.

/// A CA bundle for a kopia server that must not be used, or cannot.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CaBundleError {
    /// `trust.caBundle` was given without its content.
    #[error(
        "the content of the CA bundle for the kopia server is missing. Fix: check the ConfigMap \
         that spec.backend.kopiaServer.trust.caBundle names, and run the same kopiur version for \
         the operator and the mover"
    )]
    Missing,

    /// There is no certificate in it.
    #[error(
        "the CA bundle for the kopia server holds no PEM certificate. Fix: store the CA chain \
         PEM-encoded in the ConfigMap that spec.backend.kopiaServer.trust.caBundle names"
    )]
    NoCertificate,

    /// It holds something else as well. The bundle travels in the work spec, which anyone
    /// who may read the Job can read, so a private key must not get that far. Names the
    /// kind only, never the content.
    #[error(
        "the CA bundle for the kopia server holds {found}, but may only hold certificates: it is \
         copied into the Job in plain text. Fix: keep only the CERTIFICATE blocks in the \
         ConfigMap that spec.backend.kopiaServer.trust.caBundle names; if a private key was \
         stored there, replace it"
    )]
    NotOnlyCertificates {
        /// The kind of what was found, as a noun phrase.
        found: String,
    },
}

/// What a run through a kopia server cannot do, or could not set up. Wrapped
/// transparently by [`MoverError::Server`](super::MoverError::Server).
///
/// The first two mean the controller asked for something admission refuses, so
/// they say what to change on the CR and that the versions may differ.
#[derive(Debug, thiserror::Error)]
pub enum ServerRunError {
    /// The operation needs the repository's storage.
    #[error(
        "{operation} needs the repository's storage, but this repository is reached through a \
         kopia server (spec.backend.kopiaServer). Fix: run it where the storage is, against a \
         repository with a direct backend"
    )]
    OperationNeedsStorage {
        /// [`Operation::kind_str`](crate::workspec::Operation::kind_str).
        operation: &'static str,
    },

    /// A setting of the run needs the repository's storage.
    #[error(
        "the work spec sets `{setting}`, which kopia cannot apply through a kopia server \
         (spec.backend.kopiaServer). Fix: remove the setting from the repository and configure \
         it where the server is hosted; if it is not set, run the same kopiur version for the \
         operator and the mover"
    )]
    SettingNeedsStorage {
        /// The setting, as the work spec spells it.
        setting: &'static str,
    },

    /// A writing operation on a `mode: ReadOnly` repository. The server would carry it
    /// out, so the mover has to refuse.
    #[error(
        "{operation} writes to the repository, but the repository is read-only, so nothing was \
         run. Fix: set spec.mode: ReadWrite on the repository, or use a different repository"
    )]
    ReadOnlyRepository {
        /// [`Operation::kind_str`](crate::workspec::Operation::kind_str).
        operation: &'static str,
    },

    /// The CA bundle cannot be used. kopia would ignore that and report the server's
    /// certificate as untrusted. Transparent: the message is the inner variant's.
    #[error(transparent)]
    CaBundleInvalid(#[from] CaBundleError),

    /// `SSL_CERT_FILE` does not name the bundle, so kopia would not find it. kopia says
    /// nothing about that either.
    #[error(
        "kopia would not find the kopia server's CA bundle: ${} must be {file}, but it is {}. \
         Fix: run the same kopiur version for the operator and the mover",
        crate::env::SSL_CERT_FILE,
        .found.as_deref().unwrap_or("unset")
    )]
    CaFileNotInEnvironment {
        /// Where the work spec wants the bundle.
        file: String,
        /// What the variable holds.
        found: Option<String>,
    },

    /// The CA bundle could not be written.
    #[error(
        "could not write the kopia server's CA bundle to {file}: {source}. Fix: make sure the \
         kopia-cache emptyDir is mounted and writable by the mover's UID"
    )]
    CaFileWrite {
        /// The destination.
        file: String,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// Some members of a batch delete were refused by the server's access rules, or are
    /// not visible to the login.
    #[error(
        "of {total} snapshots to delete, the kopia server refused {refused}, which still exist, \
         and shows this login nothing of {hidden} more, which may still exist ({failed} others \
         failed or were not attempted). Fix: on the server, allow this login FULL access to the \
         snapshots and policies of their identities, then refresh or restart the server"
    )]
    DeletesRefused {
        /// Members the server's access rules protect.
        refused: usize,
        /// Members whose identity the login sees nothing of.
        hidden: usize,
        /// Members that failed for another reason or were not attempted.
        failed: usize,
        /// The batch's member count.
        total: usize,
    },
}
