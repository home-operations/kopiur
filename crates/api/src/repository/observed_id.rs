//! [`ObservedRepositoryId`]: which repository `status.uniqueId` pinned.

use std::fmt;

use crate::backend::ServerUrl;

/// What a server pin starts with in `status.uniqueId`. kopia's own unique IDs
/// are hex, so they never contain it.
const SERVER_PREFIX: &str = "kopia-server:";

/// A unique ID kopia minted: not empty, and not a `kopia-server:` pin.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NonEmptyId(String);

impl NonEmptyId {
    /// `None` when `raw` is empty or starts with `kopia-server:`, which
    /// [`ObservedRepositoryId::parse`] would read back as a server.
    pub fn new(raw: &str) -> Option<Self> {
        (!raw.is_empty() && !raw.starts_with(SERVER_PREFIX)).then(|| Self(raw.to_string()))
    }

    /// The ID; never empty.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A stored `kopia-server:` pin whose URL does not parse, kept verbatim. Only
/// [`ObservedRepositoryId::parse`] makes one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UnreadableServerPin(String);

impl UnreadableServerPin {
    /// The whole stored value, prefix included.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The repository a `Repository`/`ClusterRepository` was bootstrapped against.
///
/// Holding one means the repository *has* been bootstrapped. An absent and an
/// empty `status.uniqueId` both mean it has not, and both read as `None`.
///
/// ```
/// use kopiur_api::repository::ObservedRepositoryId;
///
/// assert_eq!(ObservedRepositoryId::parse(""), None);
/// let id = ObservedRepositoryId::parse("kopia-server:https://kopia:51515").unwrap();
/// assert!(matches!(id, ObservedRepositoryId::Server(_)));
/// // `to_string` is the form stored in status.
/// assert_eq!(id.to_string(), "kopia-server:https://kopia:51515");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ObservedRepositoryId {
    /// The unique ID kopia minted when the repository was created.
    Direct(NonEmptyId),
    /// The server's URL. A kopia server never reveals the repository's ID.
    Server(ServerUrl),
    /// A server pin whose URL cannot be read. It names no repository, so it
    /// matches none, but it still means one was bootstrapped.
    UnreadableServer(UnreadableServerPin),
}

impl ObservedRepositoryId {
    /// Read `status.uniqueId`; `None` only when it is empty.
    ///
    /// A `kopia-server:` value whose URL does not parse is
    /// [`Self::UnreadableServer`], not `None`: `None` means "never bootstrapped"
    /// and permits a create. Such a pin matches no URL, so the repository waits for
    /// the same acknowledgement as one whose URL was changed
    /// ([`validate_repository_pin`](crate::validate::validate_repository_pin)).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.strip_prefix(SERVER_PREFIX) {
            Some(url) => Some(match ServerUrl::parse(url) {
                Ok(url) => Self::Server(url),
                Err(_) => Self::UnreadableServer(UnreadableServerPin(raw.to_string())),
            }),
            None => NonEmptyId::new(raw).map(Self::Direct),
        }
    }

    /// Whether this is the kopia server at `url`. An unreadable pin is no server
    /// anybody can name, so it is never this one.
    pub fn is_server_at(&self, url: &ServerUrl) -> bool {
        match self {
            Self::Server(pinned) => pinned == url,
            Self::Direct(_) | Self::UnreadableServer(_) => false,
        }
    }
}

impl fmt::Display for ObservedRepositoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(id) => f.write_str(id.as_str()),
            Self::Server(url) => write!(f, "{SERVER_PREFIX}{url}"),
            Self::UnreadableServer(pin) => f.write_str(pin.as_str()),
        }
    }
}

#[cfg(test)]
mod tests;
