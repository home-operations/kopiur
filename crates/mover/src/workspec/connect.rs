//! [`RepositoryConnect`]: the secret-free answer to "how does this run reach the
//! repository", for storage and for a kopia server.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

mod direct;
mod server;

pub use direct::DirectConnect;
pub use server::{ServerConnectSpec, ServerTrustSpec};

/// How to reach the repository: open its storage, or log in to a kopia server.
///
/// On the wire both look like one more backend key, so a work spec for direct
/// storage has the bytes it had before servers were supported, and a mover from
/// before then refuses a server as an unknown backend instead of misreading it:
///
/// ```
/// use kopiur_mover::workspec::{DirectConnect, RepositoryConnect};
///
/// let json = r#"{"filesystem":{"path":"/repo"}}"#;
/// let wire: RepositoryConnect = serde_json::from_str(json).unwrap();
/// assert_eq!(wire, DirectConnect::Filesystem { path: "/repo".into() }.into());
/// assert_eq!(serde_json::to_string(&wire).unwrap(), json);
///
/// let server: RepositoryConnect = serde_json::from_value(serde_json::json!({
///     "kopiaServer": {
///         "url": "https://kopia:51515",
///         "trust": { "systemRoots": {} },
///         "login": { "username": "kopiur", "hostname": "home" },
///         "snapshotIdentity": "PerPolicy",
///         "mode": "ReadWrite",
///     }
/// })).unwrap();
/// assert_eq!(server.kind_str(), "KopiaServer");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryConnect {
    /// kopia opens the storage, with the repository password.
    Direct(DirectConnect),
    /// kopia logs in to a server that holds the storage and the repository password.
    Server(Box<ServerConnectSpec>),
}

/// The wire key of [`RepositoryConnect::Server`], beside the backends' own.
const SERVER_KEY: &str = "kopiaServer";

impl RepositoryConnect {
    /// Stable discriminant for logging, equal to the CRD backend's.
    pub fn kind_str(&self) -> &'static str {
        match self {
            RepositoryConnect::Direct(direct) => direct.kind_str(),
            RepositoryConnect::Server(_) => "KopiaServer",
        }
    }
}

impl From<DirectConnect> for RepositoryConnect {
    fn from(direct: DirectConnect) -> Self {
        RepositoryConnect::Direct(direct)
    }
}

impl From<ServerConnectSpec> for RepositoryConnect {
    fn from(server: ServerConnectSpec) -> Self {
        RepositoryConnect::Server(Box::new(server))
    }
}

impl Serialize for RepositoryConnect {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            RepositoryConnect::Direct(direct) => direct.serialize(serializer),
            RepositoryConnect::Server(server) => {
                serializer.serialize_newtype_variant("RepositoryConnect", 0, SERVER_KEY, server)
            }
        }
    }
}

impl<'de> Deserialize<'de> for RepositoryConnect {
    /// By hand, because `#[serde(untagged)]` would replace every reason a spec is
    /// malformed with "did not match any variant".
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// The one tagged form, so that a second key beside it is refused.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        enum Tagged {
            KopiaServer(Box<ServerConnectSpec>),
        }

        let value = serde_json::Value::deserialize(deserializer)?;
        let parsed = if value.get(SERVER_KEY).is_some() {
            serde_json::from_value(value).map(|Tagged::KopiaServer(s)| RepositoryConnect::Server(s))
        } else {
            serde_json::from_value(value).map(RepositoryConnect::Direct)
        };
        parsed.map_err(serde::de::Error::custom)
    }
}
