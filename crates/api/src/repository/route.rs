//! [`RepositoryRoute`]: how kopia reaches a repository, parsed once from the spec.
//!
//! Work that needs the storage itself (create, maintenance, throttle,
//! parameters, seeding, syncing, hosting a server) takes a [`DirectAccess`], so
//! it cannot be handed a kopia server.

use crate::backend::{
    BackendRef, DirectBackend, KopiaServerBackend, ServerLogin, ServerUrl, SnapshotIdentityMode,
    TrustAnchor,
};
use crate::common::{Encryption, SecretKeyRef};
use crate::creds::{KOPIA_PASSWORD_ENV, RepositoryCredentials};
use crate::error::{KopiaServerError, RouteError};

/// How kopia reaches a repository.
///
/// Built only by [`Self::resolve`] (or
/// [`AnyRepository::route`](super::AnyRepository::route)), which fails rather than
/// guessing when the spec is unreadable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryRoute {
    /// kopia opens the storage and holds the repository password.
    Direct(DirectAccess),
    /// kopia logs in to a repository server.
    Server(ServerAccess),
}

impl RepositoryRoute {
    /// Decide the route from `spec.backend` and `spec.encryption`.
    ///
    /// Ignores an `encryption` block beside a server, which is unused there;
    /// [`validate_repository_access`](crate::validate::validate_repository_access)
    /// refuses it.
    pub fn resolve(
        backend: BackendRef<'_>,
        encryption: Option<&Encryption>,
    ) -> Result<Self, RouteError> {
        match backend {
            BackendRef::Direct(backend) => match encryption {
                Some(encryption) => Ok(Self::Direct(DirectAccess {
                    backend,
                    encryption: encryption.clone(),
                })),
                None => Err(RouteError::MissingEncryption {
                    backend: backend.kind_str(),
                }),
            },
            BackendRef::Server(server) => Ok(Self::Server(ServerAccess::parse(server)?)),
        }
    }

    /// The Secrets kopia needs, by what they unlock.
    pub fn credentials(&self) -> RepositoryCredentials<'_> {
        match self {
            Self::Direct(d) => RepositoryCredentials::EncryptionPassword {
                password: &d.encryption.password_secret_ref,
                storage: d.backend.auth_secret_ref(),
            },
            Self::Server(s) => RepositoryCredentials::ServerUser {
                login: &s.login,
                password: &s.password_secret_ref,
            },
        }
    }
}

/// Storage kopia opens itself, with the password that decrypts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectAccess {
    backend: DirectBackend,
    encryption: Encryption,
}

impl DirectAccess {
    /// Where the blobs are.
    pub fn backend(&self) -> &DirectBackend {
        &self.backend
    }

    /// The repository password reference.
    pub fn encryption(&self) -> &Encryption {
        &self.encryption
    }
}

/// A kopia server, with every value checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerAccess {
    url: ServerUrl,
    trust: TrustAnchor,
    login: ServerLogin,
    password_secret_ref: SecretKeyRef,
    snapshot_identity: SnapshotIdentityMode,
}

impl ServerAccess {
    /// Parse the wire block, stopping at the first malformed value.
    pub fn parse(server: &KopiaServerBackend) -> Result<Self, KopiaServerError> {
        let password = &server.login.password_secret_ref;
        let key = password.key.as_deref().unwrap_or(KOPIA_PASSWORD_ENV);
        for (field, value) in [("name", password.name.as_str()), ("key", key)] {
            if value.trim().is_empty() {
                return Err(KopiaServerError::BlankPasswordSecret { field });
            }
        }
        Ok(Self {
            url: ServerUrl::parse(&server.url)?,
            trust: TrustAnchor::parse(&server.trust)?,
            login: ServerLogin::new(&server.login.username, &server.login.hostname)?,
            password_secret_ref: password.clone(),
            snapshot_identity: server.snapshot_identity,
        })
    }

    /// The server's address.
    pub fn url(&self) -> &ServerUrl {
        &self.url
    }

    /// How its certificate is verified.
    pub fn trust(&self) -> &TrustAnchor {
        &self.trust
    }

    /// The user to log in as.
    pub fn login(&self) -> &ServerLogin {
        &self.login
    }

    /// The login's password, not the repository's.
    pub fn password_secret_ref(&self) -> &SecretKeyRef {
        &self.password_secret_ref
    }

    /// Which identity snapshots are recorded under.
    pub fn snapshot_identity(&self) -> SnapshotIdentityMode {
        self.snapshot_identity
    }
}

/// Whether anything besides this operator may write snapshots here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtherWriters {
    /// Only this operator is expected to write.
    None,
    /// Other clients may write, so an unknown snapshot may be someone else's and
    /// must not be adopted or pruned by default.
    Possible,
}

impl OtherWriters {
    /// The one place this is decided.
    pub fn for_route(route: &RepositoryRoute) -> Self {
        match route {
            RepositoryRoute::Direct(_) => Self::None,
            RepositoryRoute::Server(_) => Self::Possible,
        }
    }
}

/// Whether a listing shows every snapshot in the repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogVisibility {
    /// A snapshot missing from the listing is gone.
    Full,
    /// The server lists only what the login's access rules allow, so a missing
    /// snapshot may only be hidden.
    AclScoped,
}

impl CatalogVisibility {
    /// The one place this is decided. Both snapshot-identity modes are scoped:
    /// even with broad rules, nothing proves the listing is complete.
    pub fn for_route(route: &RepositoryRoute) -> Self {
        match route {
            RepositoryRoute::Direct(_) => Self::Full,
            RepositoryRoute::Server(_) => Self::AclScoped,
        }
    }
}

#[cfg(test)]
mod tests;
