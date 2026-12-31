//! Which operations a repository behind a kopia server can take, checked where a work
//! spec is read.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{MoverWorkSpec, Operation, RepositoryConnect};
use crate::error::ServerRunError;

impl Operation {
    /// Whether this operation works on the repository's storage itself, which nobody but
    /// the server has when there is one. Exhaustive, no `_`: a new operation cannot
    /// compile until it says.
    ///
    /// A bootstrap works through both, but what it may do differs; see
    /// [`BootstrapRepositoryOp::storage_setting`](super::BootstrapRepositoryOp::storage_setting).
    pub fn needs_storage(&self) -> bool {
        match self {
            Operation::Maintenance(_)
            | Operation::Replicate(_)
            // kopia can migrate through a server, but exits 0 when the server refused
            // some of the snapshots.
            | Operation::SnapshotReplicate(_) => true,
            Operation::Snapshot(_)
            | Operation::Restore(_)
            | Operation::PartialRestore(_)
            | Operation::SnapshotDelete(_)
            | Operation::SnapshotDeleteBatch(_)
            | Operation::BootstrapRepository(_)
            | Operation::SnapshotPin(_)
            | Operation::Verify(_)
            | Operation::BrowseSession(_) => false,
        }
    }
}

impl MoverWorkSpec {
    fn check_route(&self) -> Result<(), ServerRunError> {
        match &self.repository {
            RepositoryConnect::Server(_) if self.operation.needs_storage() => {
                Err(ServerRunError::OperationNeedsStorage {
                    operation: self.operation.kind_str(),
                })
            }
            RepositoryConnect::Direct(_) | RepositoryConnect::Server(_) => Ok(()),
        }
    }
}

impl Serialize for MoverWorkSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // The inherent function that `#[serde(remote = "Self")]` generates.
        MoverWorkSpec::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for MoverWorkSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let spec = MoverWorkSpec::deserialize(deserializer)?;
        spec.check_route().map_err(serde::de::Error::custom)?;
        Ok(spec)
    }
}
