//! [`AnyRepository`]: one borrowed view over the two repository kinds.
//!
//! `Repository` and `ClusterRepository` carry separate spec/status structs with
//! the same field names, so every consumer that renders "a repository" used to
//! pluck the same fields twice. This enum is the one place that pairing is
//! written: each accessor is an exhaustive `match` over the two variants, so a
//! third repository kind cannot compile until every accessor accounts for it,
//! and the kind-only facts (`ClusterRepository.spec.allowedNamespaces`) stay at
//! the call site where they belong. Pure — no client, no IO.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, ObjectMeta};
use kube::ResourceExt;

use super::{
    CatalogStatus, ObservedRepositoryId, Repository, RepositoryHealthStatus, RepositoryPhase,
    RepositoryRoute, StorageStats, resolve_index_blob_warn_threshold,
};
use crate::ClusterRepository;
use crate::backend::Backend;
use crate::common::{
    Encryption, RepositoryKind, RepositoryMode, RepositoryRef, SecretKeyRef, create_enabled,
    repo_key,
};
use crate::error::RouteError;
use crate::seed::{SeedSpec, SeedStatus};
use crate::server::ServerStatus;

/// A borrowed `Repository` or `ClusterRepository`.
///
/// ```
/// use kopiur_api::repository::AnyRepository;
/// use kopiur_api::common::RepositoryKind;
///
/// let repo: kopiur_api::Repository = serde_json::from_value(serde_json::json!({
///     "apiVersion": "kopiur.home-operations.com/v1alpha1",
///     "kind": "Repository",
///     "metadata": { "name": "nas", "namespace": "media" },
///     "spec": {
///         "backend": { "filesystem": { "path": "/repo" } },
///         "encryption": { "passwordSecretRef": { "name": "pw" } }
///     }
/// })).unwrap();
/// let any = AnyRepository::from(&repo);
/// assert_eq!(any.kind(), RepositoryKind::Repository);
/// assert_eq!(any.namespace(), Some("media"));
/// assert_eq!(any.key(), "Repository/media/nas");
/// ```
#[derive(Debug, Clone, Copy)]
pub enum AnyRepository<'a> {
    /// A namespaced `Repository`.
    Namespaced(&'a Repository),
    /// A cluster-scoped `ClusterRepository`.
    Cluster(&'a ClusterRepository),
}

impl<'a> From<&'a Repository> for AnyRepository<'a> {
    fn from(r: &'a Repository) -> Self {
        Self::Namespaced(r)
    }
}

impl<'a> From<&'a ClusterRepository> for AnyRepository<'a> {
    fn from(r: &'a ClusterRepository) -> Self {
        Self::Cluster(r)
    }
}

/// Evaluate `$e` against whichever object `$self` holds. Expands to an
/// exhaustive two-arm `match`, never a catch-all.
macro_rules! either {
    ($self:expr, |$r:ident| $e:expr) => {
        match $self {
            AnyRepository::Namespaced($r) => $e,
            AnyRepository::Cluster($r) => $e,
        }
    };
}

impl<'a> AnyRepository<'a> {
    /// Which repository CRD this is.
    pub fn kind(self) -> RepositoryKind {
        match self {
            Self::Namespaced(_) => RepositoryKind::Repository,
            Self::Cluster(_) => RepositoryKind::ClusterRepository,
        }
    }

    /// The object's metadata.
    pub fn meta(self) -> &'a ObjectMeta {
        either!(self, |r| &r.metadata)
    }

    /// `metadata.name`, or `""` when unset.
    pub fn name(self) -> &'a str {
        self.meta().name.as_deref().unwrap_or_default()
    }

    /// kube's [`ResourceExt::name_any`] for the held object.
    pub fn name_any(self) -> String {
        either!(self, |r| r.name_any())
    }

    /// The repository's namespace; always `None` for a ClusterRepository.
    pub fn namespace(self) -> Option<&'a str> {
        match self {
            Self::Namespaced(r) => r.metadata.namespace.as_deref(),
            Self::Cluster(_) => None,
        }
    }

    /// The api's canonical identity string — the same shape as
    /// [`repo_key`](crate::common::repo_key): `Repository/<ns>/<name>` or
    /// `ClusterRepository/<name>`.
    pub fn key(self) -> String {
        let rref = RepositoryRef {
            kind: self.kind(),
            name: self.name().to_string(),
            namespace: None,
        };
        // The one formatter: an absent ref namespace resolves to the owner's,
        // which for a repository is its own namespace ("" for a cluster one,
        // which `repo_key` ignores).
        repo_key(&rref, self.namespace().unwrap_or_default())
    }

    // --- spec ---------------------------------------------------------------

    /// `spec.backend`.
    pub fn spec_backend(self) -> &'a Backend {
        either!(self, |r| &r.spec.backend)
    }

    /// `spec.encryption`; absent when the repository is reached through a server.
    pub fn encryption(self) -> Option<&'a Encryption> {
        either!(self, |r| r.spec.encryption.as_ref())
    }

    /// The reference to the password kopia opens this repository with
    /// ([`password_ref`](crate::creds::password_ref)).
    pub fn password_ref(self) -> Option<&'a SecretKeyRef> {
        crate::creds::password_ref(self.spec_backend(), self.encryption())
    }

    /// How kopia reaches this repository. An error means the spec is unreadable:
    /// park the repository, and never read it as a server.
    pub fn route(self) -> Result<RepositoryRoute, RouteError> {
        RepositoryRoute::resolve(self.spec_backend().split(), self.encryption())
    }

    /// Whether a missing repository may be created. An absent `spec.create`
    /// means yes for direct storage and no for a kopia server.
    pub fn create_enabled(self) -> bool {
        match self.spec_backend().kopia_server() {
            Some(_) => false,
            None => create_enabled(either!(self, |r| r.spec.create.as_ref())),
        }
    }

    /// Whether the operator should run maintenance. An absent `spec.maintenance`
    /// means yes for direct storage and no for a kopia server, whose maintenance
    /// belongs to whoever runs it.
    pub fn maintenance_enabled(self) -> bool {
        match self.spec_backend().kopia_server() {
            Some(_) => false,
            None => either!(self, |r| r.spec.maintenance.as_ref()).is_none_or(|m| m.enabled),
        }
    }

    /// The index-blob count that raises a warning, `0` for never. Always `0` for a
    /// kopia server, which does not show its index blobs.
    pub fn index_blob_warn_threshold(self) -> i64 {
        match self.spec_backend().kopia_server() {
            Some(_) => 0,
            None => resolve_index_blob_warn_threshold(either!(self, |r| r.spec.health.as_ref())),
        }
    }

    /// `spec.mode`.
    pub fn mode(self) -> RepositoryMode {
        either!(self, |r| r.spec.mode)
    }

    /// `spec.suspend`.
    pub fn suspend(self) -> bool {
        either!(self, |r| r.spec.suspend)
    }

    /// `spec.identityDefaults.cluster`.
    pub fn identity_cluster(self) -> Option<&'a str> {
        either!(self, |r| r
            .spec
            .identity_defaults
            .as_ref()
            .and_then(|d| d.cluster.as_deref()))
    }

    /// `spec.seed`.
    pub fn spec_seed(self) -> Option<&'a SeedSpec> {
        either!(self, |r| r.spec.seed.as_ref())
    }

    /// Whether `spec.server` is set.
    pub fn server_configured(self) -> bool {
        either!(self, |r| r.spec.server.is_some())
    }

    // --- status -------------------------------------------------------------

    /// `status.phase`.
    pub fn phase(self) -> Option<&'a RepositoryPhase> {
        either!(self, |r| r.status.as_ref().and_then(|s| s.phase.as_ref()))
    }

    /// `status.uniqueId`, parsed; `None` when the repository was never
    /// bootstrapped (the field is absent or empty).
    pub fn observed_id(self) -> Option<ObservedRepositoryId> {
        either!(self, |r| r
            .status
            .as_ref()
            .and_then(|s| s.unique_id.as_deref()))
        .and_then(ObservedRepositoryId::parse)
    }

    /// Whether this object was ever set up against a repository. The one answer to
    /// that question: an absent and an empty `status.uniqueId` both mean it was not.
    pub fn bootstrapped(self) -> bool {
        self.observed_id().is_some()
    }

    /// `status.conditions`; empty when no status was written.
    pub fn conditions(self) -> &'a [Condition] {
        either!(self, |r| r
            .status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or_default())
    }

    /// `status.backend` (the observed backend label).
    pub fn backend_status(self) -> Option<&'a str> {
        either!(self, |r| r
            .status
            .as_ref()
            .and_then(|s| s.backend.as_deref()))
    }

    /// `status.catalog`.
    pub fn catalog(self) -> Option<&'a CatalogStatus> {
        either!(self, |r| r.status.as_ref().and_then(|s| s.catalog.as_ref()))
    }

    /// `status.storageStats`.
    pub fn storage_stats(self) -> Option<&'a StorageStats> {
        either!(self, |r| r
            .status
            .as_ref()
            .and_then(|s| s.storage_stats.as_ref()))
    }

    /// `status.server`.
    pub fn server_status(self) -> Option<&'a ServerStatus> {
        either!(self, |r| r.status.as_ref().and_then(|s| s.server.as_ref()))
    }

    /// `status.seed`.
    pub fn seed(self) -> Option<&'a SeedStatus> {
        either!(self, |r| r.status.as_ref().and_then(|s| s.seed.as_ref()))
    }

    /// `status.health`.
    pub fn health(self) -> Option<&'a RepositoryHealthStatus> {
        either!(self, |r| r.status.as_ref().and_then(|s| s.health.as_ref()))
    }

    /// `status.observedGeneration`.
    pub fn observed_generation(self) -> Option<i64> {
        either!(self, |r| r
            .status
            .as_ref()
            .and_then(|s| s.observed_generation))
    }

    /// `status.resolvedCredentialVersion`.
    pub fn resolved_credential_version(self) -> Option<&'a str> {
        either!(self, |r| r
            .status
            .as_ref()
            .and_then(|s| s.resolved_credential_version.as_deref()))
    }
}
