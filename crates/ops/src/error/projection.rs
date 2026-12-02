//! [`ProjectionBlock`]: why a credential Secret is not projected into a
//! browse session's namespace.

/// Why the operator will not copy a credential Secret into a browse session's
/// namespace: the gates a backup's projection passes, read for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionBlock {
    /// Only a `ClusterRepository`'s Secrets are ever projected; a namespaced
    /// `Repository` keeps its Secrets beside it.
    NotAClusterRepository,
    /// The `ClusterRepository` does not allow its Secrets to be copied out.
    OwnerNotAllowed {
        /// The `ClusterRepository`'s name.
        repository: String,
    },
    /// The run that took this `Snapshot` did not opt into projection, so the
    /// session may not either: browsing never widens what the backup was allowed.
    ConsumerNotOptedIn {
        /// The `Snapshot`'s name.
        snapshot: String,
    },
    /// The `ClusterRepository` sets `execution.mode: Central`: its session
    /// runs in the operator namespace, and its Secrets are never copied.
    CentralExecution {
        /// The `ClusterRepository`'s name.
        repository: String,
    },
}

impl ProjectionBlock {
    /// The change that would let the operator copy it.
    pub fn fix(&self) -> String {
        match self {
            ProjectionBlock::NotAClusterRepository => {
                "keep the Repository and its Secret in the snapshot's namespace".to_string()
            }
            ProjectionBlock::OwnerNotAllowed { repository } => format!(
                "set spec.credentialProjection.allowed: true on ClusterRepository {repository}"
            ),
            ProjectionBlock::ConsumerNotOptedIn { .. } => {
                "set spec.credentialProjection.enabled: true on the SnapshotPolicy, and \
                 browse a snapshot it takes after that"
                    .to_string()
            }
            ProjectionBlock::CentralExecution { repository } => format!(
                "move the Secret into the operator namespace and point ClusterRepository \
                 {repository} at it there"
            ),
        }
    }
}

impl std::fmt::Display for ProjectionBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProjectionBlock::NotAClusterRepository => {
                f.write_str("Only a ClusterRepository's Secrets are copied for a session")
            }
            ProjectionBlock::OwnerNotAllowed { repository } => write!(
                f,
                "ClusterRepository {repository} does not allow its Secrets to be copied \
                 into other namespaces"
            ),
            ProjectionBlock::ConsumerNotOptedIn { snapshot } => write!(
                f,
                "Snapshot {snapshot} was taken without credentialProjection, so its \
                 credentials are not copied for a session either"
            ),
            ProjectionBlock::CentralExecution { repository } => write!(
                f,
                "ClusterRepository {repository} sets execution.mode: Central, so its \
                 credentials stay in the operator namespace and are never copied"
            ),
        }
    }
}
