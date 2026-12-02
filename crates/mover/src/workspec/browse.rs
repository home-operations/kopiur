//! [`BrowseSessionOp`]: a read-only browse session's payload.

use serde::{Deserialize, Serialize};

use super::RepositoryAccess;

/// Payload for a browse-session run (M7a). The session pod connects read-only,
/// signals readiness via the marker file, and idles until the TTL elapses — a
/// hard upper bound so an abandoned `kubectl kopiur browse` can never hold a
/// repository connection (and a pod) open forever.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowseSessionOp {
    /// How long (seconds) the session pod stays alive after connecting before
    /// exiting cleanly. Defaults to [`default_browse_ttl`] (15 minutes).
    #[serde(default = "default_browse_ttl")]
    pub ttl_seconds: u64,
}

impl Default for BrowseSessionOp {
    fn default() -> Self {
        BrowseSessionOp {
            ttl_seconds: default_browse_ttl(),
        }
    }
}

impl BrowseSessionOp {
    /// How a browse session opens the repository: read-only, always — the
    /// session is an interactive reader, and the read-only bit persisted in the
    /// kopia config is what makes it structurally unable to mutate anything.
    pub const REPOSITORY_ACCESS: RepositoryAccess = RepositoryAccess::ReadOnly;
}

/// The default browse-session TTL: 900 seconds (15 minutes).
fn default_browse_ttl() -> u64 {
    900
}
