//! Checked values parsed from a [`KopiaServerBackend`](super::KopiaServerBackend).

use std::fmt;

use super::ServerTrust;
use crate::consts::DEFAULT_CA_BUNDLE_KEY;
use crate::error::KopiaServerError;

/// A kopia server address, always in the form `https://host:port`.
///
/// Normalized, so two spellings of one server compare equal: the host is
/// lowercased, a trailing `/` is dropped, and an absent port becomes `443`. The
/// port is always spelled out because kopia dials `host:port` and has no default.
///
/// A path is refused along with userinfo, query and fragment: kopia ignores it,
/// so a URL that has one does not mean what its author thinks.
///
/// ```
/// use kopiur_api::backend::ServerUrl;
///
/// let url = ServerUrl::parse("https://Kopia.example.com:51515/").unwrap();
/// assert_eq!(url.as_str(), "https://kopia.example.com:51515");
/// assert!(ServerUrl::parse("http://kopia.example.com").is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerUrl(String);

impl ServerUrl {
    /// Parse and normalize `raw`. Errors never repeat `raw`, which may hold a
    /// password written there by mistake.
    pub fn parse(raw: &str) -> Result<Self, KopiaServerError> {
        let unparseable = |reason: String| KopiaServerError::UrlUnparseable { reason };
        let url = url::Url::parse(raw).map_err(|e| unparseable(e.to_string()))?;
        if url.scheme() != "https" {
            return Err(KopiaServerError::UrlNotHttps {
                scheme: url.scheme().to_string(),
            });
        }
        let extra = [
            (
                !url.username().is_empty() || url.password().is_some(),
                "a username or password",
            ),
            (url.path() != "/", "a path"),
            (url.query().is_some(), "a query"),
            (url.fragment().is_some(), "a fragment"),
        ];
        if let Some((_, part)) = extra.into_iter().find(|(present, _)| *present) {
            return Err(KopiaServerError::UrlExtraPart { part });
        }
        // The parser refuses an https URL without a host and knows its default
        // port, so the last arm is unreachable; it still has to answer.
        match (url.host_str(), url.port_or_known_default()) {
            (Some(_), Some(0)) => Err(unparseable("port 0 cannot be connected to".to_string())),
            (Some(host), Some(port)) => Ok(Self(format!("https://{host}:{port}"))),
            (None, _) | (_, None) => Err(unparseable("no host or port".to_string())),
        }
    }

    /// The normalized URL, as passed to `kopia repository connect server --url`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The SHA-256 of a server certificate: 64 lowercase hex digits.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CertFingerprint(String);

impl CertFingerprint {
    /// Parse 64 hex digits in either case, ignoring the colons `openssl` prints.
    pub fn parse(raw: &str) -> Result<Self, KopiaServerError> {
        let hex = raw.replace(':', "").to_ascii_lowercase();
        if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(hex))
        } else {
            Err(KopiaServerError::InvalidFingerprint {
                value: raw.to_string(),
            })
        }
    }

    /// The 64 hex digits, as kopia's `--server-cert-fingerprint` wants them.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CertFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A kopia server user, `username@hostname`. Each part is one or more of
/// `a-z`, `0-9`, `.`, `_` and `-`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerLogin {
    username: String,
    hostname: String,
}

impl ServerLogin {
    /// Check both parts.
    pub fn new(username: &str, hostname: &str) -> Result<Self, KopiaServerError> {
        for (field, value) in [("username", username), ("hostname", hostname)] {
            let valid = !value.is_empty()
                && value
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'));
            if !valid {
                return Err(KopiaServerError::InvalidLogin {
                    field,
                    value: value.to_string(),
                });
            }
        }
        Ok(Self {
            username: username.to_string(),
            hostname: hostname.to_string(),
        })
    }

    /// The part before the `@`.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The part after the `@`.
    pub fn hostname(&self) -> &str {
        &self.hostname
    }
}

impl fmt::Display for ServerLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.username, self.hostname)
    }
}

/// A checked [`ServerTrust`], with defaults filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustAnchor {
    /// Accept exactly this certificate.
    Fingerprint(CertFingerprint),
    /// Verify against the PEM bundle at `key` in `config_map`.
    CaBundle {
        /// Name of the `ConfigMap`; never blank.
        config_map: String,
        /// Key holding the bundle; never blank.
        key: String,
    },
    /// Verify against the image's root CAs.
    SystemRoots,
}

impl TrustAnchor {
    /// Check a wire `trust` block.
    pub fn parse(trust: &ServerTrust) -> Result<Self, KopiaServerError> {
        match trust {
            ServerTrust::Fingerprint(f) => CertFingerprint::parse(&f.sha256).map(Self::Fingerprint),
            ServerTrust::CaBundle(ca) => {
                let key = ca.key.as_deref().unwrap_or(DEFAULT_CA_BUNDLE_KEY);
                for (field, value) in [("name", ca.name.as_str()), ("key", key)] {
                    if value.trim().is_empty() {
                        return Err(KopiaServerError::BlankCaBundle { field });
                    }
                }
                Ok(Self::CaBundle {
                    config_map: ca.name.clone(),
                    key: key.to_string(),
                })
            }
            ServerTrust::SystemRoots(_) => Ok(Self::SystemRoots),
        }
    }
}
