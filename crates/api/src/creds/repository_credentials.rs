//! [`RepositoryCredentials`]: which Secrets open a repository, and what each is for.

use super::CredsSecretRef;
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

impl RepositoryCredentials<'_> {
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
