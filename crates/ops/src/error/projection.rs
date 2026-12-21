//! [`ProjectionBlock`]: why a credential Secret an opted-in snapshot asked the
//! operator to copy into a browse session's namespace is not copied.

/// Why the operator will not copy a credential Secret into a browse session's
/// namespace when the snapshot's run opted into projection (one that did not is
/// self-managed instead, never refused): the owner's allow, the gate a backup's
/// projection also passes.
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
}

impl ProjectionBlock {
    /// The changes that would let the session load `secret` in
    /// `session_namespace`.
    pub fn fix(&self, secret: &str, session_namespace: &str) -> String {
        match self {
            // Both ways out, here and below: make the copy unnecessary (or let
            // the operator make it), or stop asking for a copy and place the
            // Secret yourself. A self-placed Secret alone does not do it, since
            // the run asked for the copy; a backup of it is refused the same way.
            ProjectionBlock::NotAClusterRepository => format!(
                "keep the Repository and its Secret in the snapshot's namespace, or turn \
                 spec.credentialProjection.enabled off on the SnapshotPolicy, create Secret \
                 {secret:?} in namespace {session_namespace} yourself, and browse a snapshot \
                 it takes after that"
            ),
            ProjectionBlock::OwnerNotAllowed { repository } => format!(
                "set spec.credentialProjection.allowed: true on ClusterRepository {repository}, \
                 or turn spec.credentialProjection.enabled off on the SnapshotPolicy, create \
                 Secret {secret:?} in namespace {session_namespace} yourself, and browse a \
                 snapshot it takes after that"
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
                "The snapshot's run opted into credentialProjection, but ClusterRepository \
                 {repository} does not allow its Secrets to be copied into other namespaces"
            ),
        }
    }
}
