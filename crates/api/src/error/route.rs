//! Failures reading how a repository is reached.

use thiserror::Error;

/// A repository spec that does not say how to reach the repository.
///
/// Never treat this as "a server" or "nothing to do": park the repository with a
/// condition, keep its `Maintenance`, and release no finalizer.
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum RouteError {
    /// A storage backend without the repository password.
    #[error(
        "spec.encryption is missing, but kopia cannot open a {backend} backend without the \
         repository password. Fix: set spec.encryption.passwordSecretRef to the Secret holding it"
    )]
    MissingEncryption {
        /// The backend's [`kind_str`](crate::backend::DirectBackend::kind_str).
        backend: &'static str,
    },

    /// `spec.backend.kopiaServer` holds a malformed value.
    #[error(transparent)]
    KopiaServer(#[from] KopiaServerError),
}

/// A malformed value under `spec.backend.kopiaServer`.
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum KopiaServerError {
    /// `url` is not a URL. The value is left out because it may hold a password.
    #[error(
        "spec.backend.kopiaServer.url is not a valid URL: {reason}. Fix: write it as \
         https://host:port, e.g. https://kopia.example.com:51515"
    )]
    UrlUnparseable {
        /// The parser's reason; never contains the URL.
        reason: String,
    },

    /// `url` has another scheme. kopia clients only speak TLS.
    #[error(
        "spec.backend.kopiaServer.url uses {scheme}://, but kopia clients only connect over \
         https. Fix: write it as https://host:port, e.g. https://kopia.example.com:51515"
    )]
    UrlNotHttps {
        /// The scheme that was given.
        scheme: String,
    },

    /// `url` has something besides scheme, host and port, which kopia would ignore.
    #[error(
        "spec.backend.kopiaServer.url must be only https://host:port, but it has {part}, which \
         kopia ignores. Fix: remove it; the user goes in spec.backend.kopiaServer.login"
    )]
    UrlExtraPart {
        /// What to remove, as a noun phrase (`"a path"`).
        part: &'static str,
    },

    /// `trust.fingerprint.sha256` is not a SHA-256.
    #[error(
        "spec.backend.kopiaServer.trust.fingerprint.sha256 must be 64 hex digits, got {value:?}. \
         Fix: copy the \"SERVER CERT SHA256\" value kopia prints when the server starts"
    )]
    InvalidFingerprint {
        /// The rejected value.
        value: String,
    },

    /// `trust.caBundle` has a blank name or key.
    #[error(
        "spec.backend.kopiaServer.trust.caBundle.{field} is blank, so no CA bundle can be read. \
         Fix: set name to the ConfigMap holding the PEM bundle, and key to its key or omit it \
         for \"ca.crt\""
    )]
    BlankCaBundle {
        /// The blank field, `name` or `key`.
        field: &'static str,
    },

    /// `login.passwordSecretRef` has a blank name or key.
    #[error(
        "spec.backend.kopiaServer.login.passwordSecretRef.{field} is blank, so the login has no \
         password. Fix: set name to the Secret holding it, and key to its key or omit it for \
         \"KOPIA_PASSWORD\""
    )]
    BlankPasswordSecret {
        /// The blank field, `name` or `key`.
        field: &'static str,
    },

    /// `login.username` or `login.hostname` has a character kopia user names
    /// cannot carry here.
    #[error(
        "spec.backend.kopiaServer.login.{field} {value:?} is not a valid kopia user name part. \
         Fix: use only lowercase letters, digits, '.', '_' and '-', matching the user created \
         with `kopia server user add`"
    )]
    InvalidLogin {
        /// The offending field, `username` or `hostname`.
        field: &'static str,
        /// The rejected value.
        value: String,
    },
}
