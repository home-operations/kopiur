//! Finding recorded snapshots, and reading back whose they are.

use super::{RecordedIdentity, SourcePath, decode_login_path};
use crate::backend::SnapshotIdentityMode;
use crate::common::ResolvedIdentity;
use crate::error::{IdentityError, ValidationResult};
use crate::repository::RepositoryRoute;

/// Which recorded snapshots to look for: one source, or every path recorded
/// under a `username@hostname`.
///
/// The path is optional only where a missing one cannot reach another policy's
/// snapshots. With [`SnapshotIdentityMode::Login`] every policy shares one
/// `username@hostname`, so there a lookup always has a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedLookup {
    username: String,
    hostname: String,
    path: Option<String>,
}

impl RecordedLookup {
    /// Where the snapshots of the policy that calls itself `id` are, in the
    /// repository `route` reaches. `id.source_path` must already be the member's
    /// own path.
    ///
    /// On direct storage a policy without a path (one with no sources, which
    /// admission refuses today) looks under its `username@hostname` alone, as it
    /// always has. Through a server that is an error.
    ///
    /// ```
    /// use kopiur_api::backend::{Backend, BackendRef};
    /// use kopiur_api::common::ResolvedIdentity;
    /// use kopiur_api::identity::RecordedLookup;
    /// use kopiur_api::repository::RepositoryRoute;
    ///
    /// let backend: Backend = serde_json::from_value(serde_json::json!({ "kopiaServer": {
    ///     "url": "https://kopia.example.com:51515",
    ///     "login": { "username": "kopiur", "hostname": "cluster-a",
    ///                "passwordSecretRef": { "name": "kopia-login" } },
    ///     "snapshotIdentity": "Login",
    /// } })).unwrap();
    /// let route = RepositoryRoute::resolve(backend.split(), None).unwrap();
    ///
    /// let mut id = ResolvedIdentity {
    ///     username: "pg".into(),
    ///     hostname: "billing".into(),
    ///     source_path: Some("/pvc/data".into()),
    /// };
    /// let lookup = RecordedLookup::for_policy(&route, &id).unwrap();
    /// assert_eq!(lookup.hostname(), "cluster-a");
    /// assert_eq!(lookup.path(), Some("/billing/pg/pvc/data"));
    ///
    /// id.source_path = None;
    /// assert!(RecordedLookup::for_policy(&route, &id).is_err());
    /// ```
    pub fn for_policy(route: &RepositoryRoute, id: &ResolvedIdentity) -> ValidationResult<Self> {
        match (&id.source_path, route) {
            (Some(path), _) => {
                let path = SourcePath::parse(path)?;
                Ok(RecordedIdentity::for_route(route, id, &path)?.into())
            }
            (None, RepositoryRoute::Direct(_)) => Ok(Self::pathless(&id.username, &id.hostname)),
            (None, RepositoryRoute::Server(_)) => Err(IdentityError::PolicySourcePathMissing {
                identity: format!("{}@{}", id.username, id.hostname),
            }
            .into()),
        }
    }

    /// Every path recorded under `username@hostname`, as a `Restore` whose
    /// `source.identity` has no `sourcePath` asks for.
    ///
    /// Fails with [`SnapshotIdentityMode::Login`], where it would match every
    /// policy's snapshots.
    pub fn any_path(
        route: &RepositoryRoute,
        username: &str,
        hostname: &str,
    ) -> ValidationResult<Self> {
        match identity_mode(route) {
            SnapshotIdentityMode::PerPolicy => Ok(Self::pathless(username, hostname)),
            SnapshotIdentityMode::Login => Err(IdentityError::RecordedPathMissing {
                identity: format!("{username}@{hostname}"),
            }
            .into()),
        }
    }

    /// What a `Restore`'s `source.identity` asks for: `id` exactly as written,
    /// since it already is a recorded name.
    ///
    /// Only an absent path means every path ([`Self::any_path`]). An empty one is
    /// not a wildcard: it matches no snapshot, because kopia records none
    /// without a path. With [`SnapshotIdentityMode::Login`] both are refused.
    pub fn as_written(route: &RepositoryRoute, id: &ResolvedIdentity) -> ValidationResult<Self> {
        if let Some(recorded) = RecordedIdentity::already_recorded(id) {
            return Ok(recorded.into());
        }
        // Refuses both on a `Login` repository.
        let any = Self::any_path(route, &id.username, &id.hostname)?;
        Ok(Self {
            path: id.source_path.clone(),
            ..any
        })
    }

    /// `id` as written, to go with a kopia snapshot ID that already names one
    /// snapshot. The path may be absent on every repository, because nothing is
    /// picked by it. **Never use this without comparing the ID as well.**
    pub fn beside_snapshot_id(id: &ResolvedIdentity) -> Self {
        Self {
            path: id.source_path.clone(),
            ..Self::pathless(&id.username, &id.hostname)
        }
    }

    fn pathless(username: &str, hostname: &str) -> Self {
        Self {
            username: username.to_string(),
            hostname: hostname.to_string(),
            path: None,
        }
    }

    /// The recorded username.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The recorded hostname. Not a namespace in `Login` mode.
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// The recorded path; `None` looks at every path of the
    /// `username@hostname`.
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Whether a snapshot recorded as `recorded` is one of those looked for.
    pub fn matches(&self, recorded: &ResolvedIdentity) -> bool {
        self.username == recorded.username
            && self.hostname == recorded.hostname
            && self
                .path()
                .is_none_or(|p| recorded.source_path.as_deref() == Some(p))
    }
}

impl From<RecordedIdentity> for RecordedLookup {
    fn from(id: RecordedIdentity) -> Self {
        Self {
            username: id.username,
            hostname: id.hostname,
            path: Some(id.path),
        }
    }
}

/// What the policy that recorded a snapshot calls itself: the reverse of
/// [`RecordedIdentity::for_route`]. Read a namespace or a cluster from the
/// hostname of the result, never from the recorded one.
///
/// `None` only with [`SnapshotIdentityMode::Login`], for a snapshot of another
/// user, or of this login with a path Kopiur did not write. Treat it as someone
/// else's. Otherwise policies are recorded under their own names, so the identity
/// comes back unchanged.
///
/// ```
/// use kopiur_api::backend::Backend;
/// use kopiur_api::common::ResolvedIdentity;
/// use kopiur_api::identity::policy_identity_of;
/// use kopiur_api::repository::RepositoryRoute;
///
/// let backend: Backend = serde_json::from_value(serde_json::json!({ "kopiaServer": {
///     "url": "https://kopia.example.com:51515",
///     "login": { "username": "kopiur", "hostname": "cluster-a",
///                "passwordSecretRef": { "name": "kopia-login" } },
///     "snapshotIdentity": "Login",
/// } })).unwrap();
/// let route = RepositoryRoute::resolve(backend.split(), None).unwrap();
/// let recorded = |username: &str, hostname: &str, path: &str| ResolvedIdentity {
///     username: username.into(),
///     hostname: hostname.into(),
///     source_path: Some(path.into()),
/// };
///
/// let ours = recorded("kopiur", "cluster-a", "/billing/pg/pvc/data");
/// assert_eq!(policy_identity_of(&route, &ours), Some(recorded("pg", "billing", "/pvc/data")));
/// // The same path from another user is not Kopiur's.
/// assert_eq!(policy_identity_of(&route, &recorded("alice", "laptop", "/home/alice/docs")), None);
/// ```
pub fn policy_identity_of(
    route: &RepositoryRoute,
    recorded: &ResolvedIdentity,
) -> Option<ResolvedIdentity> {
    let server = match route {
        RepositoryRoute::Direct(_) => return Some(recorded.clone()),
        RepositoryRoute::Server(server) => server,
    };
    match server.snapshot_identity() {
        SnapshotIdentityMode::PerPolicy => Some(recorded.clone()),
        SnapshotIdentityMode::Login => {
            let login = server.login();
            if (recorded.username.as_str(), recorded.hostname.as_str())
                != (login.username(), login.hostname())
            {
                return None;
            }
            let (hostname, username, path) = decode_login_path(recorded.source_path.as_deref()?)?;
            Some(ResolvedIdentity {
                username,
                hostname,
                source_path: Some(path.as_str().to_string()),
            })
        }
    }
}

/// Direct storage records policies under their own names, like `PerPolicy`.
fn identity_mode(route: &RepositoryRoute) -> SnapshotIdentityMode {
    match route {
        RepositoryRoute::Direct(_) => SnapshotIdentityMode::PerPolicy,
        RepositoryRoute::Server(server) => server.snapshot_identity(),
    }
}

#[cfg(test)]
mod tests;
