//! Whose namespace a recorded identity names.

use kopiur_api::common::ResolvedIdentity;
use kopiur_api::identity::policy_identity_of;
use kopiur_api::repository::RepositoryRoute;
use kopiur_api::{HostClass, classify_hostname};
use kopiur_kopia::SnapshotListEntry;

/// The hostname placement reads a namespace and a cluster from.
///
/// Not simply the recorded hostname: a kopia server login may record every policy
/// under its own, which names neither. Built only by reading an identity back
/// through the repository's route.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlacementHost {
    /// The hostname of the policy that took the snapshot.
    Policy(String),
    /// Another user's snapshot. The hostname it is recorded under says nothing
    /// about this cluster, even when it happens to equal a namespace.
    Foreign(String),
}

impl PlacementHost {
    /// The hostname to place a snapshot recorded as `recorded` by.
    pub fn of(route: &RepositoryRoute, recorded: &ResolvedIdentity) -> Self {
        match policy_identity_of(route, recorded) {
            Some(policy) => Self::Policy(policy.hostname),
            None => Self::Foreign(recorded.hostname.clone()),
        }
    }

    /// [`Self::of`] for a kopia listing entry.
    pub fn of_entry(route: &RepositoryRoute, entry: &SnapshotListEntry) -> Self {
        Self::of(
            route,
            &kopiur_mover::resolve::resolved_identity_of(&entry.source),
        )
    }

    /// The hostname itself, for messages and counts.
    pub fn name(&self) -> &str {
        match self {
            Self::Policy(name) | Self::Foreign(name) => name,
        }
    }

    /// Whose snapshot it is, seen from the cluster named `cluster`.
    pub fn classify(&self, cluster: Option<&str>) -> HostClass<'_> {
        match self {
            Self::Policy(name) => classify_hostname(name, cluster),
            Self::Foreign(name) => HostClass::ForeignCluster { suffix: name },
        }
    }
}
