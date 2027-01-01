//! The `ClusterRepository` CRD — a cluster-scoped, shared kopia repository
//! operated by a platform team. ADR-0001 §3.2, ADR-0003 §3.2.
//!
//! Same spec surface as `Repository` (backend/encryption/create/moverDefaults/
//! catalog), plus a tenancy gate (`allowedNamespaces`) and per-namespace identity
//! expressions (`identityDefaults`).

use crate::backend::Backend;
use crate::common::{
    CatalogBounds, ConcurrencySpec, CreateBehavior, DeletionProtectionSpec, Encryption,
    IdentityDefaults, MoverDefaults, NamespaceDeletePolicy, RepositoryMode, ScheduleDefaults,
    default_namespace_delete_policy, default_repository_mode,
};
use crate::maintenance::RepositoryMaintenanceSpec;
use crate::repository::{
    BootstrapSpec, CatalogStatus, ObservedRepositoryParameters, RepositoryHealthSpec,
    RepositoryHealthStatus, RepositoryParameters, RepositoryPhase, StorageStats,
};
use crate::seed::{SeedSpec, SeedStatus};
use crate::server::{ClusterServerSpec, ServerStatus};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, LabelSelector};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A cluster-scoped kopia repository referenceable from allow-listed namespaces.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "ClusterRepository",
    status = "ClusterRepositoryStatus",
    shortname = "kopiacrepo",
    category = "kopiur",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Backend","type":"string","jsonPath":".status.backend"}"#,
    printcolumn = r#"{"name":"Namespaces","type":"integer","jsonPath":".status.allowedNamespaceCount"}"#,
    printcolumn = r#"{"name":"Server","type":"string","jsonPath":".status.server.endpoint"}"#,
    printcolumn = r#"{"name":"IndexBlobs","type":"integer","jsonPath":".status.storageStats.indexBlobCount","priority":1}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
// §7/§15: create-time-immutability transition rules (apiserver + CI), same set as
// the namespaced Repository — and like it, `encryption` (the password Secret reference)
// is deliberately NOT locked (kopia fixes only the resolved value; a rename with identical
// content must pass). Each `create.*` leaf is `has()`-guarded: CEL field access on an
// absent optional key raises a "no such key" error that fails the whole rule (→ 422 on
// *every* update, wedging the controller's finalizer/status writes), so we compare
// presence first and only dereference when set — see the namespaced `Repository` for the
// full rationale.
#[schemars(extend("x-kubernetes-validations" = [
    {"rule": "!has(self.create) || !has(oldSelf.create) || (has(self.create.splitter) == has(oldSelf.create.splitter) && (!has(self.create.splitter) || self.create.splitter == oldSelf.create.splitter))", "message": "create.splitter is immutable after creation"},
    {"rule": "!has(self.create) || !has(oldSelf.create) || (has(self.create.hash) == has(oldSelf.create.hash) && (!has(self.create.hash) || self.create.hash == oldSelf.create.hash))", "message": "create.hash is immutable after creation"},
    {"rule": "!has(self.create) || !has(oldSelf.create) || (has(self.create.encryption) == has(oldSelf.create.encryption) && (!has(self.create.encryption) || self.create.encryption == oldSelf.create.encryption))", "message": "create.encryption is immutable after creation"},
    {"rule": "!has(self.create) || !has(oldSelf.create) || (has(self.create.ecc) == has(oldSelf.create.ecc) && (!has(self.create.ecc) || self.create.ecc == oldSelf.create.ecc))", "message": "create.ecc is immutable after creation"},
    // How the repository is reached. `encryption` stopped being a required field so
    // that a kopia server can leave it out; the first rule keeps it required for
    // direct storage. The second protects `status.uniqueId`: a server and a storage
    // backend never pin the same thing. `backend` is required, so only its
    // `kopiaServer` key needs a guard.
    {"rule": "has(self.backend.kopiaServer) || has(self.encryption)", "message": "spec.encryption.passwordSecretRef is required unless spec.backend is kopiaServer"},
    {"rule": "has(self.backend.kopiaServer) == has(oldSelf.backend.kopiaServer)", "message": "spec.backend cannot change between direct storage and kopiaServer; create a new repository instead"}
]))]
#[serde(rename_all = "camelCase")]
pub struct ClusterRepositorySpec {
    /// Where the repository is: exactly one storage backend, or an existing kopia
    /// server.
    pub backend: Backend,
    /// Repository password. A reference without a `namespace` means the operator's;
    /// credential projection needs it to be set.
    /// Required for direct storage; must be left out with `backend.kopiaServer`,
    /// where only the server knows the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<Encryption>,
    /// What to do when the repository does not yet exist (absent means it must already exist).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<CreateBehavior>,
    /// Initialize this repository from an existing replica on its FIRST
    /// bootstrap (issue #380) — a disaster-recovery entry point.
    ///
    /// Armed only while the repository has never been initialized
    /// (`status.uniqueId` unset) **and** the mover's connect reports the backend
    /// uninitialized; on an already-initialized repository it is a documented
    /// no-op (`Seeded=True`, reason `AlreadyInitialized`), so it is safe to
    /// leave standing in a GitOps manifest. When armed it also replaces
    /// `spec.create`'s fallback: the repository is seeded or the bootstrap
    /// fails, never silently created empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<SeedSpec>,
    /// Tuning for the bootstrap/discovery mover Job (`<name>-discovery`) that
    /// connects/creates an object-store repository the operator cannot reach
    /// in-process (and re-runs for catalog re-scans).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap: Option<BootstrapSpec>,
    /// Base mover configuration inherited by every mover this repository spawns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover_defaults: Option<MoverDefaults>,
    /// Scheduling defaults (`timezone`, `jitter`) inherited by consumers that don't
    /// set their own equivalent field — backup, verification, replication, and
    /// maintenance schedules; set once here instead of repeating it on every cron.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_defaults: Option<ScheduleDefaults>,
    /// Bounds materialization of `origin: discovered` `Snapshot` CRs from the kopia catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CatalogBounds>,
    /// Which namespaces are permitted to reference this repository.
    pub allowed_namespaces: AllowedNamespaces,
    /// Identity defaults (CEL `*Expr`) applied when consumers don't override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_defaults: Option<IdentityDefaults>,
    /// Optional kopia web-UI server (the target `namespace` is required).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ClusterServerSpec>,
    /// Maintenance control; `maintenance.namespace` selects where the owned `Maintenance` CR lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<RepositoryMaintenanceSpec>,
    /// What happens to this repository's snapshots when a consuming namespace is deleted.
    #[serde(default = "default_namespace_delete_policy")]
    #[schemars(default = "default_namespace_delete_policy")]
    pub on_namespace_delete: NamespaceDeletePolicy,
    /// Mass-deletion circuit breaker for this repository's Snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_protection: Option<DeletionProtectionSpec>,
    /// Concurrency limits for mover Jobs against this repository (absent = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<ConcurrencySpec>,
    /// Repository-owner gate for projecting credential Secrets into a foreign consumer namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<ClusterRepoCredentialProjection>,
    /// Where the backup movers of this repository's consumers run (absent =
    /// each consumer's own namespace). **Experimental**: `mode: Central`
    /// depends on the alpha Kubernetes `CrossNamespaceVolumeDataSource` feature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<ExecutionSpec>,
    /// Access mode: `ReadWrite` (default) or `ReadOnly` (serves restores only).
    #[serde(default = "default_repository_mode")]
    #[schemars(default = "default_repository_mode")]
    pub mode: RepositoryMode,
    /// Pause ALL new work against this cluster repository (backups, restores, maintenance, replication, seeding, verification); held work resumes once unsuspended.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspend: bool,
    /// Repository health thresholds (tunes the index-blob-count warning).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<RepositoryHealthSpec>,
    /// Mutable kopia repository parameters, re-applied on bootstrap whenever they drift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<RepositoryParameters>,
}

/// `ClusterRepository.spec.execution`: where the mover Jobs of this
/// repository's consumers run.
/// A sub-object so placement knobs slot in without API breakage.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionSpec {
    /// `InNamespace` runs each mover beside the object it works for, in the
    /// consumer's namespace. `Central` runs it in the operator namespace, so
    /// that no mover pod and no repository credential enters the workload
    /// namespace.
    ///
    /// A central backup of a PVC crosses namespaces through CSI: the operator
    /// creates a temporary PVC in the operator namespace whose cross-namespace
    /// `dataSourceRef` names a `VolumeSnapshot` of the source
    /// (`copyMethod: Snapshot`, also for each member of a
    /// `groupBy: VolumeGroupSnapshot` group) or the source PVC itself
    /// (`copyMethod: Clone`), authorized by a `ReferenceGrant` it creates
    /// beside that object. The mover mounts every source at a fixed path; the
    /// path kopia records (`sourcePathOverride` included) is unchanged.
    /// `copyMethod: Direct` on a PVC and a `stream` source cannot leave the
    /// workload namespace, and an NFS source would be mounted outside the
    /// reach of that namespace's Pod Security rules: all three fail the
    /// `Snapshot` with the reason.
    ///
    /// A central restore fills a temporary PVC in the operator namespace, and
    /// its volume is then handed to the PVC that claims the `Restore`: one the
    /// user wrote (`target.populator`), or one the operator creates
    /// (`target.pvc`, when no PVC of that name exists). A restore into an
    /// existing PVC and a `target.streamExec` restore still run in the
    /// consumer's namespace.
    ///
    /// Verification, pins and browse sessions read only the repository and
    /// run in the operator namespace. A browse session is created by its user,
    /// who therefore needs access to that namespace.
    ///
    /// It needs, on the cluster: the repository's credential Secret(s) (and a
    /// filesystem backend's PVC) in the operator namespace; and, for a backup
    /// of a PVC, the `CrossNamespaceVolumeDataSource` feature gate on
    /// kube-apiserver and kube-controller-manager, the same gate on the CSI
    /// driver's external-provisioner, and the Gateway API `ReferenceGrant`
    /// CRD. A central mover's `mover.cache` of `mode: Persistent` keeps its
    /// cache PVC in the operator namespace, beside the mover.
    pub mode: ExecutionMode,
}

/// Where a repository's mover Jobs run. Closed enum.
///
/// ```
/// use kopiur_api::ExecutionMode;
///
/// assert_eq!(ExecutionMode::default(), ExecutionMode::InNamespace);
/// assert_eq!(serde_json::to_value(ExecutionMode::Central).unwrap(), "Central");
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum ExecutionMode {
    /// In the `Snapshot`'s own namespace, beside the source PVC (the default).
    #[default]
    InNamespace,
    /// In the operator namespace, reading a cross-namespace CSI snapshot restore.
    Central,
}

/// The repository-owner side of credential projection on a `ClusterRepository`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterRepoCredentialProjection {
    /// When `true`, the owner permits projecting this repository's credential Secret(s) into a consumer namespace.
    #[serde(default)]
    pub allowed: bool,
}

/// The set of namespaces permitted to reference this `ClusterRepository` (exactly one of).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AllowedNamespaces {
    /// Explicit namespace names.
    List(Vec<String>),
    /// Match namespaces by label.
    Selector(LabelSelector),
    /// Allow all namespaces (must be `true`).
    All(bool),
}

impl AllowedNamespaces {
    /// Stable discriminant string for status/metrics.
    ///
    /// ```
    /// use kopiur_api::cluster_repository::AllowedNamespaces;
    ///
    /// let ns = AllowedNamespaces::List(vec!["production".into(), "staging".into()]);
    /// assert_eq!(ns.kind_str(), "List");
    /// assert_eq!(AllowedNamespaces::All(true).kind_str(), "All");
    /// ```
    pub fn kind_str(&self) -> &'static str {
        match self {
            AllowedNamespaces::List(_) => "List",
            AllowedNamespaces::Selector(_) => "Selector",
            AllowedNamespaces::All(_) => "All",
        }
    }
}

/// Observed state of a `ClusterRepository`; mirrors `RepositoryStatus` plus `allowedNamespaceCount`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterRepositoryStatus {
    /// Current lifecycle phase (shared with `Repository`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RepositoryPhase>,
    /// `metadata.generation` of the `spec` last reconciled; drives staleness detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// `resourceVersion` of the password Secret the controller last connected with.
    ///
    /// A `filesystem` backend with no `volume` connects inside the controller, which
    /// records the version it read at every attempt, failed ones included. Every
    /// other backend connects in a mover Job, which records the version read just
    /// before that Job was created, and only when the Job connected. A repository
    /// that was already `Ready` before its mover connects recorded a version gets
    /// the Secret's current version on its next reconcile.
    ///
    /// Read it together with `phase` and `observedGeneration`: it proves a connect
    /// only while the repository is `Ready` for its current spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_credential_version: Option<String>,
    /// Kopia repository unique ID, pinned on the first successful bootstrap.
    ///
    /// Its presence is the "this repository has been Ready" flag that makes
    /// auto-create one-way in time: `spec.create.enabled` governs the FIRST
    /// bootstrap only, and once this is set kopiur will never create a fresh
    /// empty repository over the backend, however empty the backend goes. A
    /// wiped backend therefore parks at `Failed` with reason
    /// `RepositoryReinitializeBlocked` instead of being silently re-created.
    ///
    /// To deliberately re-initialize a wiped repository, annotate it with
    /// `kopiur.home-operations.com/allow-reinitialize` set to THIS value; the
    /// ack is honored only while it matches, so the new ID minted by a
    /// successful re-initialize makes it inert. This discards the history the
    /// old repository held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_id: Option<String>,
    /// What the last seed attempt did (`spec.seed`); absent on a repository that
    /// was never seeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<SeedStatus>,
    /// Mirror of `spec.backend` discriminant for the print column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Number of namespaces currently resolved by `spec.allowedNamespaces`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_namespace_count: Option<i64>,
    /// Repository size and snapshot counts from the last catalog scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_stats: Option<StorageStats>,
    /// Catalog-materialization status (discovered-backup count, last refresh).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CatalogStatus>,
    /// Resolved kopia server endpoint/auth, pinned by the reconciler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerStatus>,
    /// Last `reverify-requested-at` token honored (RFC3339): a `Snapshot`'s
    /// re-probe nudge on a `Ready` repository, or a user's retry of a terminally
    /// `Failed` one. The loop guard that keeps each request a one-shot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reverify_at: Option<String>,
    /// Backend health-probe state (`spec.health.probe`), when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<RepositoryHealthStatus>,
    /// The kopia repository parameters actually observed at the last bootstrap. Compare
    /// against `spec.parameters` to see whether a declared value landed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<ObservedRepositoryParameters>,
    /// Standard Kubernetes conditions (e.g. `Connected`, `MaintenanceOwned`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}

#[cfg(test)]
mod tests;
