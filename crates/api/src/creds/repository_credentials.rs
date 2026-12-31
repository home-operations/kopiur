//! [`RepositoryCredentials`]: which Secrets open a repository, and what each is for.

use super::{CredsSecretRef, KOPIA_PASSWORD_ENV};
use crate::backend::ServerLogin;
use crate::common::{SecretKeyRef, SecretRef};

/// The Secrets that open a repository.
///
/// Both variants carry a password, and they are not interchangeable: one decrypts
/// the repository, the other only logs in to a server that does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepositoryCredentials<'a> {
    /// kopia opens the storage itself.
    EncryptionPassword {
        /// The password that decrypts the repository.
        password: &'a SecretKeyRef,
        /// The storage backend's own keys, when it names a Secret.
        storage: Option<&'a SecretRef>,
    },
    /// kopia logs in to a repository server.
    ServerUser {
        /// The user.
        login: &'a ServerLogin,
        /// That user's password.
        password: &'a SecretKeyRef,
    },
}

impl<'a> RepositoryCredentials<'a> {
    /// The password's Secret, whichever password it is. Both reach kopia as
    /// `KOPIA_PASSWORD`.
    pub fn password(&self) -> &'a SecretKeyRef {
        match self {
            Self::EncryptionPassword { password, .. } | Self::ServerUser { password, .. } => {
                password
            }
        }
    }

    /// The path of [`Self::password`] in the repository's spec, for messages.
    pub fn password_field(&self) -> &'static str {
        match self {
            Self::EncryptionPassword { .. } => "spec.encryption.passwordSecretRef",
            Self::ServerUser { .. } => "spec.backend.kopiaServer.login.passwordSecretRef",
        }
    }

    /// The key of the password in its Secret, defaulting to [`KOPIA_PASSWORD_ENV`].
    pub fn password_key(&self) -> &'a str {
        self.password().key.as_deref().unwrap_or(KOPIA_PASSWORD_ENV)
    }

    /// The distinct Secrets a mover Job needs, password first, each with the
    /// namespace it is read from. `repo_namespace` fills in a reference that names
    /// none; pass `None` for a `ClusterRepository`.
    pub fn secret_refs(&self, repo_namespace: Option<&str>) -> Vec<CredsSecretRef> {
        let source = |name: &str, namespace: Option<&str>| CredsSecretRef {
            name: name.to_string(),
            namespace: namespace.or(repo_namespace).map(str::to_string),
        };
        match self {
            Self::EncryptionPassword { password, storage } => {
                let mut refs = vec![source(&password.name, password.namespace.as_deref())];
                if let Some(s) = storage
                    && s.name != password.name
                {
                    refs.push(source(&s.name, s.namespace.as_deref()));
                }
                refs
            }
            Self::ServerUser { password, login: _ } => {
                vec![source(&password.name, password.namespace.as_deref())]
            }
        }
    }
}

#[cfg(test)]
mod tests;
