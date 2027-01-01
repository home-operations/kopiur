//! [`ServerConnectSpec`]: logging in to a kopia repository server.

use kopiur_api::KopiaServerError;
use kopiur_api::backend::{
    CertFingerprint, ServerLogin, ServerUrl, SnapshotIdentityMode, TrustAnchor,
};
use kopiur_api::common::RepositoryMode;
use kopiur_api::repository::ServerAccess;
use serde::{Deserialize, Serialize};

use crate::error::CaBundleError;
use crate::server_ca::check_ca_pem;

/// A kopia server and the user to log in as.
///
/// The user's password is not here: it arrives as `KOPIA_PASSWORD` in the
/// environment, like a repository password.
///
/// Values are parsed while deserializing, so a run never starts with an address or a
/// fingerprint kopia would misread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Wire", into = "Wire")]
pub struct ServerConnectSpec {
    /// The server's address.
    pub url: ServerUrl,
    /// How its certificate is verified.
    pub trust: ServerTrustSpec,
    /// The user to log in as. Not necessarily the identity of a snapshot, which is the
    /// work spec's [`identity`](super::super::MoverWorkSpec::identity).
    pub login: ServerLogin,
    /// Which identity snapshots are recorded under. The catalog scan needs it to read a
    /// policy's own hostname back out of a `Login` path.
    pub snapshot_identity: SnapshotIdentityMode,
    /// See [`Self::mode`]. Private, so that it can only be given to [`Self::new`].
    mode: RepositoryMode,
}

/// How the mover verifies a kopia server's certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerTrustSpec {
    /// Accept exactly this certificate.
    Fingerprint(CertFingerprint),
    /// Verify against a CA bundle.
    ///
    /// kopia has no flag for one and does not store it either: it reads the file
    /// `SSL_CERT_FILE` names, on every command. So the mover writes `pem` to `file`
    /// before it runs kopia, and [`build_job`](crate::jobs::build_job) puts `file` into
    /// the container's environment, where commands exec'd into the pod find it too.
    CaBundle {
        /// Absolute path in the mover pod: [`crate::env::SERVER_CA_FILE`].
        file: String,
        /// The PEM bundle. Content rather than a `ConfigMap` reference, because the pod
        /// can run in a namespace that does not have the `ConfigMap`.
        pem: String,
    },
    /// Verify against the root CAs of the mover image.
    SystemRoots,
}

impl ServerConnectSpec {
    /// The login for `access` to a repository whose `spec.mode` is `mode`.
    ///
    /// The mode is an argument, and mandatory on the wire, because a kopia server
    /// carries out writes on a `--readonly` connection. Only the mover can refuse them,
    /// and nothing would tell a forgotten mode from `ReadWrite`.
    ///
    /// `ca_bundle_pem` is the content `trust.caBundle` refers
    /// to; it is ignored for the other kinds of trust.
    ///
    /// Fails when a `trust.caBundle` has no content, or anything but certificates: the
    /// content becomes part of the Job.
    pub fn new(
        access: &ServerAccess,
        mode: RepositoryMode,
        ca_bundle_pem: Option<String>,
    ) -> Result<Self, CaBundleError> {
        let trust = match access.trust() {
            TrustAnchor::Fingerprint(pin) => ServerTrustSpec::Fingerprint(pin.clone()),
            TrustAnchor::CaBundle { .. } => {
                let pem = ca_bundle_pem.ok_or(CaBundleError::Missing)?;
                check_ca_pem(&pem)?;
                ServerTrustSpec::CaBundle {
                    file: crate::env::SERVER_CA_FILE.to_string(),
                    pem,
                }
            }
            TrustAnchor::SystemRoots => ServerTrustSpec::SystemRoots,
        };
        Ok(Self {
            url: access.url().clone(),
            trust,
            login: access.login().clone(),
            snapshot_identity: access.snapshot_identity(),
            mode,
        })
    }

    /// The repository's `spec.mode`. On `ReadOnly` the run may only read, whatever its
    /// operation is.
    pub fn mode(&self) -> RepositoryMode {
        self.mode
    }

    /// The kopia client's form.
    pub fn to_kopia(&self) -> kopiur_kopia::ServerConnect {
        kopiur_kopia::ServerConnect {
            url: self.url.to_string(),
            fingerprint: match &self.trust {
                ServerTrustSpec::Fingerprint(pin) => Some(pin.to_string()),
                ServerTrustSpec::CaBundle { .. } | ServerTrustSpec::SystemRoots => None,
            },
            username: self.login.username().to_string(),
            hostname: self.login.hostname().to_string(),
        }
    }

    /// The file `SSL_CERT_FILE` has to name for this run, if any.
    pub fn ca_file(&self) -> Option<&str> {
        match &self.trust {
            ServerTrustSpec::CaBundle { file, .. } => Some(file),
            ServerTrustSpec::Fingerprint(_) | ServerTrustSpec::SystemRoots => None,
        }
    }
}

/// The JSON of a [`ServerConnectSpec`].
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wire {
    url: String,
    trust: WireTrust,
    login: WireLogin,
    snapshot_identity: SnapshotIdentityMode,
    mode: RepositoryMode,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum WireTrust {
    Fingerprint { sha256: String },
    CaBundle { file: String, pem: String },
    SystemRoots {},
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLogin {
    username: String,
    hostname: String,
}

impl TryFrom<Wire> for ServerConnectSpec {
    type Error = KopiaServerError;

    fn try_from(wire: Wire) -> Result<Self, KopiaServerError> {
        Ok(Self {
            url: ServerUrl::parse(&wire.url)?,
            trust: match wire.trust {
                WireTrust::Fingerprint { sha256 } => {
                    ServerTrustSpec::Fingerprint(CertFingerprint::parse(&sha256)?)
                }
                WireTrust::CaBundle { file, pem } => ServerTrustSpec::CaBundle { file, pem },
                WireTrust::SystemRoots {} => ServerTrustSpec::SystemRoots,
            },
            login: ServerLogin::new(&wire.login.username, &wire.login.hostname)?,
            snapshot_identity: wire.snapshot_identity,
            mode: wire.mode,
        })
    }
}

impl From<ServerConnectSpec> for Wire {
    fn from(spec: ServerConnectSpec) -> Self {
        Self {
            url: spec.url.to_string(),
            trust: match spec.trust {
                ServerTrustSpec::Fingerprint(pin) => WireTrust::Fingerprint {
                    sha256: pin.to_string(),
                },
                ServerTrustSpec::CaBundle { file, pem } => WireTrust::CaBundle { file, pem },
                ServerTrustSpec::SystemRoots => WireTrust::SystemRoots {},
            },
            login: WireLogin {
                username: spec.login.username().to_string(),
                hostname: spec.login.hostname().to_string(),
            },
            snapshot_identity: spec.snapshot_identity,
            mode: spec.mode,
        }
    }
}
