//! [`RecordedIdentity`]: the `username@hostname:path` kopia actually stores.
//!
//! A [`ResolvedIdentity`] is what a policy calls itself. A kopia server login that
//! may only write as itself records something else, so everything handed to kopia
//! goes through [`RecordedIdentity::for_route`].
//!
//! ## Login paths
//!
//! With [`SnapshotIdentityMode::Login`] every policy is recorded under one
//! `username@hostname`, so the policy's own identity moves into the path:
//!
//! ```text
//! /<enc(hostname)>/<enc(username)><source path>      source path starts with '/'
//! /<enc(hostname)>/<enc(username)>%/<source path>    source path does not
//! ```
//!
//! * `enc` replaces `%` with `%25` and `/` with `%2F`, uppercase, and nothing else.
//! * The source path is appended unchanged.
//!
//! No two inputs give the same path. An encoded name contains no `/`, so the
//! second and third `/` end the hostname and the username. In an encoded name
//! every `%` is followed by `25` or `2F`, so a `%` right before the third `/` can
//! only be the marker. What remains is the source path, byte for byte.

use std::fmt;

use crate::backend::SnapshotIdentityMode;
use crate::common::ResolvedIdentity;
use crate::error::ValidationResult;
use crate::repository::RepositoryRoute;
use crate::validate::{validate_identity_component, validate_source_path};

mod lookup;

pub use lookup::{RecordedLookup, policy_identity_of};

/// A kopia source path: not empty, no control characters.
///
/// Mandatory because kopia reads `username@hostname:` as "every path", which would
/// match another policy's snapshots.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourcePath(String);

impl SourcePath {
    /// Check `raw` with [`validate_source_path`].
    pub fn parse(raw: &str) -> ValidationResult<Self> {
        validate_source_path("sourcePath", raw)?;
        Ok(Self(raw.to_string()))
    }

    /// The path; never empty.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The identity kopia records a snapshot under. `Display` gives kopia's
/// `username@hostname:path`.
///
/// ```
/// use kopiur_api::backend::Backend;
/// use kopiur_api::common::{Encryption, ResolvedIdentity};
/// use kopiur_api::identity::{RecordedIdentity, SourcePath};
/// use kopiur_api::repository::RepositoryRoute;
///
/// let backend: Backend =
///     serde_json::from_value(serde_json::json!({ "s3": { "bucket": "b" } })).unwrap();
/// let encryption: Encryption =
///     serde_json::from_value(serde_json::json!({ "passwordSecretRef": { "name": "pw" } })).unwrap();
/// let route = RepositoryRoute::resolve(backend.split(), Some(&encryption)).unwrap();
///
/// let id = ResolvedIdentity {
///     username: "pg".into(),
///     hostname: "billing".into(),
///     source_path: None,
/// };
/// let path = SourcePath::parse("/pvc/data").unwrap();
/// let recorded = RecordedIdentity::for_route(&route, &id, &path).unwrap();
/// assert_eq!(recorded.to_string(), "pg@billing:/pvc/data");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecordedIdentity {
    username: String,
    hostname: String,
    path: String,
}

impl RecordedIdentity {
    /// The identity `id` is recorded under in the repository `route` reaches.
    ///
    /// `path` is the source path after any per-member resolution.
    /// `id.source_path` is ignored, since it may name the policy's path rather than
    /// the member's.
    ///
    /// Fails when a name breaks [`validate_identity_component`]. kopia splits on
    /// the first `@` and `:` with no escaping, so `pg` on host `h:/a` would be
    /// recorded as `pg` on host `h`. Every route is checked, `Login` included,
    /// where a bad name would encode but never decode.
    pub fn for_route(
        route: &RepositoryRoute,
        id: &ResolvedIdentity,
        path: &SourcePath,
    ) -> ValidationResult<Self> {
        validate_identity_component("resolved username", &id.username)?;
        validate_identity_component("resolved hostname", &id.hostname)?;
        let as_policy = || Self {
            username: id.username.clone(),
            hostname: id.hostname.clone(),
            path: path.0.clone(),
        };
        Ok(match route {
            RepositoryRoute::Direct(_) => as_policy(),
            RepositoryRoute::Server(server) => match server.snapshot_identity() {
                SnapshotIdentityMode::PerPolicy => as_policy(),
                SnapshotIdentityMode::Login => Self {
                    username: server.login().username().to_string(),
                    hostname: server.login().hostname().to_string(),
                    path: encode_login_path(&id.hostname, &id.username, path),
                },
            },
        })
    }

    /// An identity kopia already stores, taken as it is: from a listing, from
    /// `Snapshot.status.snapshot.identity`, or from `Restore.spec.source.identity`.
    ///
    /// `None` without a path, which names no single source. Never pass a policy's
    /// own identity; that is [`Self::for_route`].
    pub fn already_recorded(id: &ResolvedIdentity) -> Option<Self> {
        let path = id.source_path.as_deref().filter(|p| !p.is_empty())?;
        Some(Self {
            username: id.username.clone(),
            hostname: id.hostname.clone(),
            path: path.to_string(),
        })
    }

    /// The recorded username.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The recorded hostname. Not a namespace in `Login` mode; see
    /// [`decode_login_path`].
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// The recorded path; never empty.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl fmt::Display for RecordedIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}:{}", self.username, self.hostname, self.path)
    }
}

/// Ends the username of a source path that does not start with `/`.
const RELATIVE_MARKER: char = '%';

fn encode_login_path(hostname: &str, username: &str, path: &SourcePath) -> String {
    let enc = |name: &str| name.replace('%', "%25").replace('/', "%2F");
    let (host, user, path) = (enc(hostname), enc(username), path.as_str());
    if path.starts_with('/') {
        format!("/{host}/{user}{path}")
    } else {
        format!("/{host}/{user}{RELATIVE_MARKER}/{path}")
    }
}

/// Read a `Login`-mode path back into `(hostname, username, source path)`.
///
/// `None` for anything [`RecordedIdentity::for_route`] could not have written: a malformed
/// or lowercase escape, an empty name, a name
/// [`validate_identity_component`] refuses, or a marker before an absolute path.
/// Treat such a snapshot as someone else's.
///
/// A foreign path of the same shape (`/home/alice/docs`) decodes too. Use
/// [`policy_identity_of`], which checks the login first.
///
/// ```
/// use kopiur_api::identity::{SourcePath, decode_login_path};
///
/// assert_eq!(
///     decode_login_path("/billing/team%2Fpg/pvc/data"),
///     Some((
///         "billing".to_string(),
///         "team/pg".to_string(),
///         SourcePath::parse("/pvc/data").unwrap(),
///     )),
/// );
/// assert_eq!(decode_login_path("/billing/team%2fpg/pvc/data"), None);
/// ```
pub fn decode_login_path(path: &str) -> Option<(String, String, SourcePath)> {
    let (host, rest) = path.strip_prefix('/')?.split_once('/')?;
    let (user, tail) = rest.split_at(rest.find('/')?);
    let (user, source) = match user.strip_suffix(RELATIVE_MARKER) {
        Some(user) => {
            let relative = tail.strip_prefix('/')?;
            if relative.starts_with('/') {
                return None;
            }
            (user, relative)
        }
        None => (user, tail),
    };
    let name = |raw: &str| {
        let name = decode_name(raw)?;
        validate_identity_component("name", &name).ok()?;
        Some(name)
    };
    Some((name(host)?, name(user)?, SourcePath::parse(source).ok()?))
}

/// Undo `enc`; `None` on a `%` that does not start `%25` or `%2F`.
fn decode_name(raw: &str) -> Option<String> {
    let mut parts = raw.split('%');
    let mut out = parts.next()?.to_string();
    for part in parts {
        let (c, rest) = match (part.strip_prefix("25"), part.strip_prefix("2F")) {
            (Some(rest), _) => ('%', rest),
            (None, Some(rest)) => ('/', rest),
            (None, None) => return None,
        };
        out.push(c);
        out.push_str(rest);
    }
    Some(out)
}

#[cfg(test)]
mod tests;
