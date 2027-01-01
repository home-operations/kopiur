//! The `Repository` CRD — a namespaced kopia repository. ADR-0003 §3.1.

use crate::backend::Backend;
use crate::common::{
    CatalogBounds, ConcurrencySpec, CreateBehavior, DeletionProtectionSpec, Encryption,
    FailurePolicy, IdentityDefaults, MoverDefaults, NamespaceDeletePolicy, RepositoryMode,
    ScheduleDefaults, default_namespace_delete_policy, default_repository_mode,
};
use crate::maintenance::RepositoryMaintenanceSpec;
use crate::seed::SeedSpec;
use crate::server::ServerSpec;
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod any;
mod health;
mod observed_id;
mod parameters;
mod phase;
mod route;
mod status;

pub use any::AnyRepository;
pub use health::{
    ProbeOnFailure, RepositoryHealthProbeSpec, RepositoryHealthSpec,
    resolve_index_blob_warn_threshold,
};
#[cfg(test)]
use health::{
    default_health_probe_enabled, default_health_probe_failure_threshold,
    default_health_probe_interval, default_index_blob_warn_threshold, default_probe_on_failure,
};
pub use observed_id::{NonEmptyId, ObservedRepositoryId, UnreadableServerPin};
pub use parameters::{
    BlobRetention, EpochParameters, ObservedBlobRetention, ObservedEpochParameters,
    ObservedRepositoryParameters, RepositoryParameters, RetentionWindow,
};
pub use phase::RepositoryPhase;
pub use route::{CatalogVisibility, DirectAccess, OtherWriters, RepositoryRoute, ServerAccess};
pub use status::{
    CatalogCoverage, CatalogStatus, RepositoryHealthStatus, RepositoryStatus, ServerConnectInputs,
    StorageStats,
};

/// A kopia repository owned by one namespace, referenced by `SnapshotPolicy`s and `Restore`s.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "Repository",
    namespaced,
    status = "RepositoryStatus",
    shortname = "kopiarepo",
    category = "kopiur",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Backend","type":"string","jsonPath":".status.backend"}"#,
    printcolumn = r#"{"name":"Server","type":"string","jsonPath":".status.server.endpoint"}"#,
    printcolumn = r#"{"name":"IndexBlobs","type":"integer","jsonPath":".status.storageStats.indexBlobCount","priority":1}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
// §7/§15: create-time-immutability transition rules in the CRD schema (apiserver + CI),
// complementing the webhook checks. The `create.*` rules only bite when `create` is present on both
// sides. `encryption` (the password Secret reference) is deliberately NOT locked: kopia fixes only
// the resolved password value in the repo format, never the Secret name/key, and the reference is
// not a reliable proxy (a rename with identical content must not be rejected — that broke GitOps).
// Each leaf is `has()`-guarded: CEL field access on an absent optional key raises a "no such key"
// error (which fails the WHOLE rule → 422 on *every* update, blocking the controller's
// finalizer/status writes), so we compare presence first and only dereference when set — the common
// `create: {enabled: true}` case (no splitter/hash/encryption/ecc) must reconcile, not wedge.
// Mirrors the webhook's None-vs-Some semantics in `validate::diff_immutable_repo_fields`.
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
pub struct RepositorySpec {
    /// Where the repository is: exactly one storage backend, or an existing kopia
    /// server.
    pub backend: Backend,
    /// Repository password (a Secret reference).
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
    /// Identity defaults (CEL `*Expr`) applied when consumers don't override.
    /// Set `cluster` when this repository's backend is shared across clusters
    /// (e.g. one bucket backed up from more than one Kubernetes cluster) — the
    /// default kopia identity hostname then becomes `<namespace>.<cluster>`
    /// instead of bare `<namespace>`, so same-named namespaces on different
    /// clusters never collide. Same semantics as `ClusterRepository`'s field of
    /// the same name (ADR-0004 §5); a consumer's explicit `spec.identity` still
    /// wins over anything here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_defaults: Option<IdentityDefaults>,
    /// Optional kopia web-UI server, exposed via a `Service` in this namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerSpec>,
    /// Maintenance control; when absent or enabled the reconciler creates and owns a `Maintenance` CR.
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
    /// Access mode: `ReadWrite` (default) or `ReadOnly` (serves restores only).
    #[serde(default = "default_repository_mode")]
    #[schemars(default = "default_repository_mode")]
    pub mode: RepositoryMode,
    /// Pause ALL new work against this repository (backups, restores, maintenance, replication, seeding, verification); held work resumes once unsuspended.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspend: bool,
    /// Repository health thresholds (tunes the index-blob-count warning).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<RepositoryHealthSpec>,
    /// Mutable kopia repository parameters, re-applied on bootstrap whenever they drift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<RepositoryParameters>,
}

/// Tuning for the bootstrap/discovery mover Job, shared by `Repository` and
/// `ClusterRepository`. Bootstrap connects (or, with `create`, creates) an
/// object-store repository the operator cannot reach in-process.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapSpec {
    /// Failure policy for the bootstrap Job. `activeDeadlineSeconds` caps how long
    /// a connect may run before the Job is marked failed (default 120s); raise it
    /// for a slow backend — e.g. an rclone remote whose repository metadata and
    /// indexes load through kopia's embedded `rclone serve`/WebDAV bridge, or a
    /// large repository whose cold-cache connect outgrows the default. The value
    /// is a BASE, not a ceiling: after consecutive deadline-killed attempts the
    /// operator escalates the effective deadline itself (doubling per attempt, up
    /// to 30 minutes or the configured value, whichever is larger — never below
    /// it), so a slow-but-alive backend self-heals without a spec edit.
    /// `backoffLimit` bounds retries. `podStartupDeadlineSeconds` is accepted for
    /// shape parity but is not honored by the bootstrap Job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<FailurePolicy>,
}

#[cfg(test)]
mod tests;
