//! What a repository reached through a kopia server cannot do.

use std::fmt;

use thiserror::Error;

/// A spec that is well-formed but asks a kopia server connection for something
/// it cannot do, or changes which repository an object means.
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum ServerAccessError {
    /// A repository field that only works when kopia opens the storage itself.
    #[error(
        "{path} does not work with spec.backend.kopiaServer: {why}. Fix: {fix}",
        path = field.path(), why = field.why(), fix = field.fix()
    )]
    FieldNeedsStorage {
        /// The field that was set.
        field: StorageOnlyField,
    },

    /// An object that needs the storage names a repository behind a server.
    #[error(
        "{path} is {repository}, which is reached through a kopia server (spec.backend.kopiaServer), \
         but {why}. Fix: {fix}",
        path = consumer.field(), why = consumer.why(), fix = consumer.fix()
    )]
    ConsumerNeedsStorage {
        /// What wanted the storage.
        consumer: StorageOnlyConsumer,
        /// The repository, as `Kind name` or `Kind namespace/name`.
        repository: String,
    },

    /// An UPDATE moved between direct storage and a kopia server.
    #[error(
        "spec.backend cannot change from {from} to {to}: whether kopia opens the storage or logs \
         in to a server decides which repository this object means. Fix: create a new \
         Repository/ClusterRepository instead"
    )]
    AccessKindChanged {
        /// The old backend's [`kind_str`](crate::backend::Backend::kind_str).
        from: &'static str,
        /// The new backend's.
        to: &'static str,
    },

    /// `status.uniqueId` pins the other way of reaching a repository.
    #[error(
        "spec.backend is {backend}, but status.uniqueId {pinned:?} says this object was set up \
         against {expected}, so it may be a different repository, and spec.backend cannot be \
         changed back. Fix: create a Repository/ClusterRepository under another name for the \
         new backend, or delete this one and create it again"
    )]
    PinMismatch {
        /// The current backend's `kind_str`.
        backend: &'static str,
        /// The stored pin.
        pinned: String,
        /// What the pin stands for, as a noun phrase.
        expected: &'static str,
    },

    /// The server URL changed on a repository that has been in use.
    #[error(
        "spec.backend.kopiaServer.url now points at {url}, and kopia cannot tell whether that \
         server holds the same repository. Fix: restore the old URL, or if it is the same \
         repository, set the annotation {annotation}: {url}",
        annotation = crate::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION
    )]
    UrlChangeNotAcknowledged {
        /// The new URL, normalized, so it carries no password.
        url: String,
    },

    /// The change of URL is acknowledged, but the repository has not connected there yet.
    #[error(
        "spec.backend.kopiaServer.url now points at {url}, and no connect to that server has \
         worked yet, so nothing else is started against it. Fix: usually nothing, this goes on \
         after the repository's own check; if that fails, the repository's conditions say why"
    )]
    UrlNotConnectedYet {
        /// The new URL, normalized, so it carries no password.
        url: String,
    },

    /// A namespaced `Repository` behind a server is used from another namespace.
    #[error(
        "Repository {repository} is behind a kopia server, so it cannot be used from namespace \
         {consumer}: whoever can edit it could have any Secret of {consumer} sent to a server of \
         their choice, and its own Secret is never copied. Fix: use a ClusterRepository, or a \
         Repository in {consumer}"
    )]
    ForeignNamespace {
        /// `<namespace>/<name>`.
        repository: String,
        /// The namespace that would supply the Secret.
        consumer: String,
    },

    /// `status.uniqueId` is a server pin whose URL cannot be read.
    #[error(
        "status.uniqueId {pinned:?} does not hold a readable server URL, so there is no \
         telling whether this object was set up against {url} \
         (spec.backend.kopiaServer.url). Fix: if it is the same repository, set the \
         annotation {annotation}: {url}",
        annotation = crate::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION
    )]
    PinUnreadable {
        /// The stored pin.
        pinned: String,
        /// The URL in the spec, normalized, so it carries no password.
        url: String,
    },

    /// `maxParallelSnapshots` on a policy whose snapshots share the login's identity.
    #[error(
        "spec.upload.maxParallelSnapshots cannot be used with {repository}: with \
         snapshotIdentity: Login every policy shares one kopia identity, and kopia stores this \
         limit on the identity, so policies would overwrite each other's. Fix: remove it, or set \
         snapshotIdentity: PerPolicy on the repository"
    )]
    SharedIdentityLimit {
        /// The repository, as `Kind name` or `Kind namespace/name`.
        repository: String,
    },
}

/// A `Repository`/`ClusterRepository` field that needs direct storage access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageOnlyField {
    /// `spec.encryption`.
    Encryption,
    /// `spec.create`.
    Create,
    /// `spec.seed`.
    Seed,
    /// `spec.parameters`.
    Parameters,
    /// `spec.maintenance`, unless `enabled: false`.
    Maintenance,
    /// `spec.moverDefaults.throttle`.
    Throttle,
    /// `spec.health.indexBlobWarnThreshold`.
    IndexBlobWarnThreshold,
    /// `spec.server`.
    Server,
}

impl StorageOnlyField {
    /// Every field.
    pub const ALL: [Self; 8] = [
        Self::Encryption,
        Self::Create,
        Self::Seed,
        Self::Parameters,
        Self::Maintenance,
        Self::Throttle,
        Self::IndexBlobWarnThreshold,
        Self::Server,
    ];

    /// The full field path.
    pub fn path(self) -> &'static str {
        match self {
            Self::Encryption => "spec.encryption",
            Self::Create => "spec.create",
            Self::Seed => "spec.seed",
            Self::Parameters => "spec.parameters",
            Self::Maintenance => "spec.maintenance.enabled: true",
            Self::Throttle => "spec.moverDefaults.throttle",
            Self::IndexBlobWarnThreshold => "spec.health.indexBlobWarnThreshold",
            Self::Server => "spec.server",
        }
    }

    fn why(self) -> &'static str {
        match self {
            Self::Encryption => {
                "only the server knows the repository password, and kopia logs in with \
                 spec.backend.kopiaServer.login instead"
            }
            Self::Create => "a client cannot create a repository through a server",
            Self::Seed => "a client cannot copy a repository into a server's storage",
            Self::Parameters => "only whoever runs the server can change repository parameters",
            Self::Maintenance => {
                "maintenance needs the storage, so it is run by whoever runs the server"
            }
            Self::Throttle => "kopia limits storage traffic, which only the server produces",
            Self::IndexBlobWarnThreshold => "a client cannot count a server's index blobs",
            Self::Server => "hosting a web UI needs the storage and the repository password",
        }
    }

    fn fix(self) -> &'static str {
        match self {
            Self::Encryption => "remove spec.encryption",
            Self::Create => "remove spec.create, and create the repository on the server",
            Self::Seed => "remove spec.seed, and fill the repository on the server",
            Self::Parameters => "remove spec.parameters",
            Self::Maintenance => "remove spec.maintenance, or set spec.maintenance.enabled: false",
            Self::Throttle => "remove spec.moverDefaults.throttle, and set limits on the server",
            Self::IndexBlobWarnThreshold => {
                "remove spec.health.indexBlobWarnThreshold, or set it to 0"
            }
            Self::Server => "remove spec.server, and use the server's own web UI",
        }
    }
}

/// A reference that must resolve to a repository kopia opens itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageOnlyConsumer {
    /// `Maintenance.spec.repository`.
    Maintenance,
    /// `RepositoryReplication.spec.sourceRef`.
    RepositoryReplicationSource,
    /// `SnapshotReplication.spec.sourceRef`.
    SnapshotReplicationSource,
    /// `SnapshotReplication.spec.destinationRef`.
    SnapshotReplicationDestination,
    /// `spec.seed.from.repository` on a repository.
    SeedSource,
}

impl StorageOnlyConsumer {
    /// Every consumer.
    pub const ALL: [Self; 5] = [
        Self::Maintenance,
        Self::RepositoryReplicationSource,
        Self::SnapshotReplicationSource,
        Self::SnapshotReplicationDestination,
        Self::SeedSource,
    ];

    /// The full path of the reference.
    pub fn field(self) -> &'static str {
        match self {
            Self::Maintenance => "spec.repository",
            Self::RepositoryReplicationSource | Self::SnapshotReplicationSource => "spec.sourceRef",
            Self::SnapshotReplicationDestination => "spec.destinationRef",
            Self::SeedSource => "spec.seed.from.repository",
        }
    }

    fn why(self) -> &'static str {
        match self {
            Self::Maintenance => "maintenance needs the storage itself",
            Self::RepositoryReplicationSource => {
                "a RepositoryReplication copies the storage itself"
            }
            Self::SnapshotReplicationSource | Self::SnapshotReplicationDestination => {
                "a SnapshotReplication does not support kopia servers"
            }
            Self::SeedSource => "seeding does not support kopia servers",
        }
    }

    fn fix(self) -> &'static str {
        match self {
            Self::Maintenance => {
                "delete this Maintenance, and run maintenance where the server runs"
            }
            Self::RepositoryReplicationSource
            | Self::SnapshotReplicationSource
            | Self::SnapshotReplicationDestination
            | Self::SeedSource => "use a repository whose backend is direct storage",
        }
    }
}

impl fmt::Display for StorageOnlyField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.path())
    }
}
