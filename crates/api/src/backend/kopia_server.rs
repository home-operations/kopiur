//! A repository reached through someone else's `kopia server`.
//!
//! [`KopiaServerBackend`] is the wire form: its fields are plain strings, because
//! a type that refuses a bad value while deserializing would break the whole
//! watch over one bad object. The parsed values ([`ServerUrl`],
//! [`CertFingerprint`], [`ServerLogin`], [`TrustAnchor`]) are built by
//! [`RepositoryRoute::resolve`](crate::repository::RepositoryRoute::resolve).

use crate::common::SecretKeyRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod parsed;

pub use parsed::{CertFingerprint, ServerLogin, ServerUrl, TrustAnchor};

/// A kopia repository server that owns the storage and the repository password.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KopiaServerBackend {
    /// The server's address, as `https://host:port`. The port defaults to 443;
    /// kopia's own server listens on 51515 unless told otherwise.
    pub url: String,
    /// How to verify the server's certificate; defaults to the system's root CAs.
    #[serde(default)]
    pub trust: ServerTrust,
    /// The kopia user to log in as.
    pub login: ServerLoginSpec,
    /// Which identity snapshots are recorded under; defaults to `PerPolicy`.
    #[serde(default)]
    pub snapshot_identity: SnapshotIdentityMode,
}

/// The user a mover logs in to a kopia server as (`username@hostname`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerLoginSpec {
    /// The part before the `@`: lowercase letters, digits, `.`, `_` and `-`.
    pub username: String,
    /// The part after the `@`: lowercase letters, digits, `.`, `_` and `-`.
    pub hostname: String,
    /// The user's password; `key` defaults to `KOPIA_PASSWORD`. This is not the
    /// repository password, which only the server knows.
    pub password_secret_ref: SecretKeyRef,
}

/// How a kopia server's certificate is verified.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ServerTrust {
    /// Accept exactly one certificate, by its fingerprint. The usual choice for
    /// the self-signed certificate kopia generates.
    Fingerprint(FingerprintTrust),
    /// Verify against a PEM CA bundle in a `ConfigMap`.
    CaBundle(CaBundleTrust),
    /// Verify against the root CAs shipped with the mover image.
    SystemRoots(SystemRootsTrust),
}

impl Default for ServerTrust {
    fn default() -> Self {
        Self::SystemRoots(SystemRootsTrust {})
    }
}

/// A pinned server certificate.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FingerprintTrust {
    /// SHA-256 of the certificate as 64 hex digits, with or without colons.
    pub sha256: String,
}

/// A CA bundle held in a `ConfigMap`, in the repository's own namespace or, for
/// a `ClusterRepository`, the operator's.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CaBundleTrust {
    /// Name of the `ConfigMap`.
    pub name: String,
    /// Key holding the PEM bundle; defaults to `ca.crt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// System root CAs; no settings yet.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SystemRootsTrust {}

/// Which identity a kopia server records snapshots under.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum SnapshotIdentityMode {
    /// Each policy keeps its own `username@hostname`. The server admin must allow
    /// the login to write as other users, which also lets it read and delete
    /// their snapshots.
    #[default]
    PerPolicy,
    /// Everything is recorded under the login, with the policy's identity in the
    /// path. Needs no extra server access rules.
    Login,
}

#[cfg(test)]
mod tests;
