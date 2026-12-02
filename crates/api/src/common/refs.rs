//! Object references: Secret / ConfigMap keys, TLS, `RepositoryRef` (and its
//! normalization), `PolicyRef`, `ObjectRef`.

use crate::common::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Reference to a key within a `Secret`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeyRef {
    /// Name of the `Secret`.
    pub name: String,
    /// Namespace of the `Secret`; absent = same namespace as the referrer. A
    /// `ClusterRepository` is cluster-scoped and has no namespace of its own, so when IT
    /// reads the `Secret` (to connect, to bootstrap, or to run its repository server) an
    /// absent namespace means the operator's namespace (`KOPIUR_NAMESPACE`). A workload
    /// mover (Snapshot/Restore/Maintenance) still needs the `Secret` in its OWN namespace —
    /// `envFrom` is namespace-local — so put it there, or use `credentialProjection`, which
    /// needs this namespace set EXPLICITLY to know what to copy. Set it whenever anything
    /// other than the operator itself reads the `Secret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Which key inside the `Secret` to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Reference to an entire `Secret` (the operator reads well-known keys from it).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretRef {
    /// Name of the `Secret`.
    pub name: String,
    /// Namespace of the `Secret`; absent = same namespace as the referrer. A
    /// `ClusterRepository` is cluster-scoped and has no namespace of its own, so when IT
    /// reads the `Secret` (to connect, to bootstrap, or to run its repository server) an
    /// absent namespace means the operator's namespace (`KOPIUR_NAMESPACE`). A workload
    /// mover (Snapshot/Restore/Maintenance) still needs the `Secret` in its OWN namespace —
    /// `envFrom` is namespace-local — so put it there, or use `credentialProjection`, which
    /// needs this namespace set EXPLICITLY to know what to copy. Set it whenever anything
    /// other than the operator itself reads the `Secret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Reference to a key within a `ConfigMap` (e.g. a CA bundle). The ref carries no
/// `namespace` field: it always resolves in the referrer's namespace for a namespaced
/// `Repository`. A `ClusterRepository` is cluster-scoped and has no namespace of its own,
/// so for it the ref resolves in the operator's namespace (`KOPIUR_NAMESPACE`) — put the
/// `ConfigMap` there.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConfigMapKeyRef {
    /// Name of the `ConfigMap` holding the value (e.g. a CA bundle). Resolved in the
    /// referrer's namespace for a namespaced `Repository`, and in the operator's
    /// namespace (`KOPIUR_NAMESPACE`) for a `ClusterRepository` (cluster-scoped, no
    /// namespace of its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_map_name: Option<String>,
    /// Which key inside the `ConfigMap` to read; defaults to `ca.crt` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// TLS settings for object-store backends.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TlsConfig {
    /// CA bundle (PEM) used to verify the endpoint's certificate, sourced from a `ConfigMap`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle_ref: Option<ConfigMapKeyRef>,
    /// Skip TLS certificate verification (still uses TLS); maps to kopia's `--disable-tls-verification`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure_skip_verify: bool,
    /// Disable TLS entirely and talk plain HTTP; maps to kopia's `--disable-tls`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_tls: bool,
}

/// Reference from a consumer CR to a `Repository` or `ClusterRepository`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryRef {
    /// Which repository CRD this points at; defaults to [`RepositoryKind::Repository`].
    #[serde(default)]
    pub kind: RepositoryKind,
    /// Name of the referenced `Repository`/`ClusterRepository`.
    pub name: String,
    /// Cross-namespace `Repository` reference; ignored/forbidden for `ClusterRepository`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// A normalized, comparable repository key for a consumer's [`RepositoryRef`]
/// resolved from `owner_namespace` (the consuming CR's namespace). Two
/// references are "the same repository" only when their keys match. Pure +
/// exhaustive over [`RepositoryKind`]. Hoisted from the webhook's
/// identity-collision module so the validator, the webhook, and child-naming
/// all normalize identically (the webhook re-exports this).
///
/// - `Repository` → `"Repository/<effective-ns>/<name>"` (effective-ns is
///   `ref.namespace` or the owner's namespace).
/// - `ClusterRepository` → `"ClusterRepository/<name>"` (namespace-free).
///
/// ```
/// use kopiur_api::common::{RepositoryKind, RepositoryRef, repo_key};
///
/// let r = RepositoryRef { kind: RepositoryKind::Repository, name: "nas".into(), namespace: None };
/// assert_eq!(repo_key(&r, "backups"), "Repository/backups/nas");
/// let c = RepositoryRef { kind: RepositoryKind::ClusterRepository, name: "shared".into(), namespace: None };
/// assert_eq!(repo_key(&c, "backups"), "ClusterRepository/shared");
/// ```
pub fn repo_key(repo: &RepositoryRef, owner_namespace: &str) -> String {
    match repo.kind {
        RepositoryKind::Repository => {
            let ns = repo.namespace.as_deref().unwrap_or(owner_namespace);
            format!("Repository/{ns}/{}", repo.name)
        }
        RepositoryKind::ClusterRepository => format!("ClusterRepository/{}", repo.name),
    }
}

/// Normalize a [`RepositoryRef`] against the namespace it resolves relative to
/// (`owner_namespace`, the consuming CR's namespace): a namespaced `Repository`
/// ref carries its EFFECTIVE namespace explicitly (so a later reader can
/// re-resolve it from anywhere — e.g. after the owning recipe is gone); a
/// cluster-scoped `ClusterRepository` ref carries none (the webhook forbids
/// one). This is the one normal form every pin uses — `status.resolved.repository`
/// (the controller's run-time pin) and `Snapshot.spec.repository` (the
/// mint-time pin a multi-repo fan-out child or replication copy CR carries) —
/// so [`repo_key`] over a normalized ref is namespace-independent. Exhaustive
/// over [`RepositoryKind`].
pub fn normalized_repository_ref(r: &RepositoryRef, owner_namespace: &str) -> RepositoryRef {
    match r.kind {
        RepositoryKind::Repository => RepositoryRef {
            kind: RepositoryKind::Repository,
            name: r.name.clone(),
            namespace: Some(
                r.namespace
                    .clone()
                    .unwrap_or_else(|| owner_namespace.to_string()),
            ),
        },
        RepositoryKind::ClusterRepository => RepositoryRef {
            kind: RepositoryKind::ClusterRepository,
            name: r.name.clone(),
            namespace: None,
        },
    }
}

/// Reference to a `SnapshotPolicy` CR.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyRef {
    /// Name of the referenced `SnapshotPolicy`.
    pub name: String,
    /// Namespace of the `SnapshotPolicy`; absent = same namespace as the referrer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Generic name/namespace reference to another namespaced object (e.g. a `Snapshot` CR or PVC).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObjectRef {
    /// Name of the referenced object.
    pub name: String,
    /// Namespace of the referenced object; absent = same namespace as the referrer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl RepositoryRef {
    /// True if this reference points at the given repository.
    ///
    /// `owner_namespace` is the namespace of the resource that holds the ref
    /// (e.g. the `Maintenance` CR's own namespace), used to resolve a namespaced
    /// `Repository` reference that omits `namespace`. The match is exhaustive over
    /// [`RepositoryKind`] (ADR §5.5):
    ///
    /// - [`RepositoryKind::Repository`]: kind+name must match AND the effective
    ///   namespace (`self.namespace` or `owner_namespace`) must equal
    ///   `target_namespace`.
    /// - [`RepositoryKind::ClusterRepository`]: kind+name must match; namespace is
    ///   ignored on both sides (cluster-scoped).
    ///
    /// `target_namespace` is `None` for a `ClusterRepository` target.
    ///
    /// ```
    /// use kopiur_api::common::{RepositoryKind, RepositoryRef};
    ///
    /// // A namespaced ref that omits `namespace` resolves against the owner's namespace.
    /// let r = RepositoryRef { kind: RepositoryKind::Repository, name: "nas".into(), namespace: None };
    /// assert!(r.resolves_to("apps", RepositoryKind::Repository, "nas", Some("apps")));
    /// assert!(!r.resolves_to("apps", RepositoryKind::Repository, "nas", Some("other")));
    ///
    /// // A cluster-scoped target ignores namespace entirely.
    /// let cr = RepositoryRef {
    ///     kind: RepositoryKind::ClusterRepository,
    ///     name: "hetzner".into(),
    ///     namespace: None,
    /// };
    /// assert!(cr.resolves_to("apps", RepositoryKind::ClusterRepository, "hetzner", None));
    /// // Kind must match even when names collide.
    /// assert!(!r.resolves_to("apps", RepositoryKind::ClusterRepository, "nas", None));
    /// ```
    pub fn resolves_to(
        &self,
        owner_namespace: &str,
        target_kind: RepositoryKind,
        target_name: &str,
        target_namespace: Option<&str>,
    ) -> bool {
        if self.kind != target_kind || self.name != target_name {
            return false;
        }
        match self.kind {
            RepositoryKind::Repository => {
                Some(self.namespace.as_deref().unwrap_or(owner_namespace)) == target_namespace
            }
            RepositoryKind::ClusterRepository => true,
        }
    }
}
