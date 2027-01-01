//! The mover work spec: the JSON contract between the controller and a mover
//! pod.
//!
//! Per ADR §4.10, the controller writes a `ConfigMap` per `Snapshot`/`Restore`
//! run with the resolved identity, paths, hook plan, and options; the mover
//! reads it from a downward-API-mounted file. This module is **pure data** plus
//! serde — no kube, no kopia subprocess. It is exhaustively round-trip tested.
//!
//! The spec carries *resolved* values only (identity already rendered, repo
//! connect info concrete). The mover never re-derives anything: it executes
//! exactly what the controller decided.

//!
//! Split by operation family: this module holds the envelope
//! ([`MoverWorkSpec`], [`Operation`], [`RepositoryAccess`], and the resolved
//! identity / target / hook / option blocks every run carries); each operation's
//! payload and the pure helpers over it live in a submodule re-exported here.

use serde::{Deserialize, Serialize};

mod bootstrap;
mod browse;
mod connect;
mod maintenance;
mod parameters;
mod policy;
mod replicate;
mod restore;
mod route;
mod seed;
mod snapshot;
mod throttle;
mod verify;

pub use bootstrap::{BootstrapRepositoryOp, CreateBlock, CreateOptionsSpec};
pub use browse::BrowseSessionOp;
pub use connect::{DirectConnect, RepositoryConnect, ServerConnectSpec, ServerTrustSpec};
pub use maintenance::{MaintenanceOp, RestampPolicy, maintenance_restamp_target};
pub use parameters::{
    BlobRetentionSpec, EpochParametersSpec, blob_retention_drift, epoch_drift,
    observed_blob_retention, observed_epoch, parameters_drift,
};
pub use policy::{
    KOPIA_KEEP_MAX, PolicyArgsSpec, SourcePolicyPlan, identity_retention_policy,
    retention_pin_policy,
};
pub use replicate::{
    IdentityMatcherSpec, MirrorSourcePruningSpec, NoPruningSpec, PolicyCopyModeSpec, PruningSpec,
    ReplicateOp, ReplicationRepositoryRef, ReplicationRetentionSpec, ReplicationSourceRef,
    SnapshotReplicateOp,
};
pub use restore::{
    RestoreOp, RestoreOutput, RestoreScope, RestoreSelection, RestoreSelector,
    partial_restore_problem, restore_operation, restore_output, restore_scope,
};
pub use seed::{
    SeedConnectSource, SeedMigrateSpec, SeedModeSpec, SeedOpSpec, SeedRepositoryConnect,
    SeedSyncSpec,
};
pub use snapshot::{
    KOPIUR_PIN_NAME, RecipeCreateFlags, SnapshotAnchor, SnapshotDeleteBatchOp, SnapshotDeleteItem,
    SnapshotDeleteOp, SnapshotInput, SnapshotOp, SnapshotPinOp, StreamExecSpec, snapshot_input,
};
pub use throttle::ThrottleSpec;
pub use verify::{DeepVerify, QuickVerify, VerifyOp, VerifyTier};

/// Which operation this mover run performs. Externally tagged so exactly one
/// operation payload is representable (mirrors the api crate's enum discipline;
/// a new variant cannot compile until every `match` handles it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    /// Create a kopia snapshot of `source` and report stats back to the Snapshot.
    Snapshot(SnapshotOp),
    /// Restore a snapshot's contents into `target`.
    Restore(RestoreOp),
    /// Restore ONLY `RestoreOp::paths` out of a snapshot into `target` (#689).
    ///
    /// Same payload as [`Operation::Restore`], but a distinct variant on
    /// purpose: a mover that predates partial restore ignores the unknown
    /// `paths` FIELD and would silently run a FULL in-place restore over a live
    /// volume, whereas an unknown VARIANT is a hard work-spec parse error. So a
    /// controller paired with an older pinned mover image fails closed. Build it
    /// with [`restore_operation`]; a `partialRestore` without paths is rejected
    /// by [`partial_restore_problem`].
    PartialRestore(RestoreOp),
    /// Delete a snapshot from the repository (finalizer path, deletionPolicy:
    /// Delete).
    SnapshotDelete(SnapshotDeleteOp),
    /// Delete MANY snapshots from the repository over one connect (mass-deletion
    /// protection): one mover Job per repository, rather than one per `Snapshot`
    /// CR, when a bulk deletion is approved. Each member is deleted independently
    /// via the same self-healing logic as [`Operation::SnapshotDelete`] (the
    /// mover's `delete_one`). Nothing emits this operation yet — it is wired by
    /// a later milestone; adding it here is an upgrade-safe no-op.
    SnapshotDeleteBatch(SnapshotDeleteBatchOp),
    /// Bootstrap a repository: connect (adopt an existing repo), or — when
    /// `autoCreate` and the backend is reachable with valid creds — create it,
    /// then report its identity + catalog back to the controller. The
    /// connect/create lifecycle for object-store backends the controller cannot
    /// reach in-process (ADR §5.4). Result is written to the work-spec ConfigMap,
    /// not the CR status (the controller owns the Repository status).
    BootstrapRepository(BootstrapRepositoryOp),
    /// Run `kopia maintenance run` (quick or full) for a repository the
    /// controller cannot reach in-process. The mover reads the ownership lease,
    /// applies the takeover policy, runs maintenance when it holds the lease, and
    /// PATCHes the `Maintenance` `.status` directly (ADR §3.7/§5.4).
    Maintenance(MaintenanceOp),
    /// Reconcile a single snapshot's kopia-side pin state with `Snapshot.spec.pin`
    /// (ADR-0005 §13(c)). `pin: true` runs `kopia snapshot pin --add`, `pin: false`
    /// runs `--remove`, so kopia's own maintenance/expire honors the pin on object
    /// stores. The GFS-retention exemption is wired separately in the controller;
    /// this op is the kopia-side half. Idempotent.
    SnapshotPin(SnapshotPinOp),
    /// Verify a snapshot's restorability (ADR-0005 §4). `quick` runs `kopia snapshot
    /// verify` (blob-level); `deep` scratch-restores the latest snapshot into an
    /// ephemeral volume and (optionally) checks the result against a CEL
    /// `successExpr`. Owns its own connect lifecycle like maintenance.
    Verify(VerifyOp),
    /// Mirror the source repository's blobs to a destination backend
    /// (`kopia repository sync-to`), ADR-0005 §13(d). Connect to the source (the
    /// `repository` field), then sync to `destination`. PATCHes the
    /// `RepositoryReplication` `.status`. Owns its own connect lifecycle like
    /// maintenance.
    Replicate(ReplicateOp),
    /// Hold a **read-only** repository connection open for an interactive
    /// `kubectl kopiur browse` session (M7a). Connects with `--readonly`, writes
    /// the readiness marker ([`crate::env::READY_MARKER`]) so the pod's
    /// readinessProbe (`kopiur-mover ready`) passes, then sleeps for
    /// `ttlSeconds` and exits cleanly. The CLI drives the actual reads
    /// ([`kopiur_kopia::SessionCmd`]) via pod exec; the mover never PATCHes a
    /// status (`targetRef` names nothing the controller owns).
    BrowseSession(BrowseSessionOp),
    /// Logical (snapshot-level) replication for a `SnapshotReplication` CR:
    /// connect to the SOURCE repository (the work-spec `repository` field)
    /// read-only with persisted credentials, connect to `destination`
    /// read-write under a second kopia config, `kopia snapshot migrate
    /// --source-config` the selected identities into the destination,
    /// post-verify (kopia exits 0 on per-source failures), reconcile dest-side
    /// `origin: replicated` Snapshot copy CRs, and prune per the carried
    /// pruning mode. PATCHes the `SnapshotReplication` `.status`. Owns its own
    /// (dual) connect lifecycle like [`Operation::Replicate`].
    SnapshotReplicate(SnapshotReplicateOp),
}

impl Operation {
    /// Stable discriminant string for logging/metrics.
    pub fn kind_str(&self) -> &'static str {
        match self {
            Operation::Snapshot(_) => "Snapshot",
            Operation::Restore(_) => "Restore",
            Operation::PartialRestore(_) => "PartialRestore",
            Operation::SnapshotDelete(_) => "SnapshotDelete",
            Operation::SnapshotDeleteBatch(_) => "SnapshotDeleteBatch",
            Operation::BootstrapRepository(_) => "BootstrapRepository",
            Operation::Maintenance(_) => "Maintenance",
            Operation::SnapshotPin(_) => "SnapshotPin",
            Operation::Verify(_) => "Verify",
            Operation::Replicate(_) => "Replicate",
            Operation::BrowseSession(_) => "BrowseSession",
            Operation::SnapshotReplicate(_) => "SnapshotReplicate",
        }
    }
}

/// How a mover run connects to a repository: read-write, or `kopia repository
/// connect --readonly`. Every repository a mover opens has one, and a
/// filesystem repository mounted `readOnly: true` MUST be opened `ReadOnly`.
///
/// That pairing is not tidiness. kopia AUTO-COMPACTS the manifest set on every
/// load once it holds 16 or more manifest contents, and compaction WRITES; the
/// only client it spares is one opened read-only. A read-write connection over a
/// read-only volume therefore fails ordinary reads — `snapshot list`, `snapshot
/// restore` — with `read-only file system` whenever the repository's writers
/// happen to have left the count at the threshold. That is what made restores
/// from filesystem repositories fail intermittently with `MoverJobFailed` (the
/// `E2E (populator-fanout)` flake), pinned against the real binary by
/// `crates/kopia/tests/integration_readonly_manifest_compaction.rs`.
///
/// The other direction is harmless — a writable mount under a `--readonly`
/// connect (a `mode: ReadOnly` repository's bootstrap) never makes kopia write.
/// So a read-only mount is derived FROM the access ([`Self::mounts_read_only`]):
/// every repository volume is built by [`crate::repo_meta::filesystem_repo_volume`],
/// which takes the access, never a literal; the controller's
/// `repository_volumes_are_built_only_by_the_access_typed_helper` guard enforces that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryAccess {
    /// Connect read-write; the repository's volume must be mounted writable.
    ReadWrite,
    /// Connect with `kopia repository connect --readonly`; the repository's
    /// volume may (and, for a flow that only reads, should) be mounted
    /// `readOnly: true`.
    ReadOnly,
}

impl RepositoryAccess {
    /// Whether the kopia connection is opened `--readonly`.
    pub fn connects_read_only(self) -> bool {
        match self {
            RepositoryAccess::ReadOnly => true,
            RepositoryAccess::ReadWrite => false,
        }
    }

    /// The `readOnly` for the volume of a repository opened with this access,
    /// at a site whose mount follows its access. Read-only exactly when the
    /// connect is, so a read-only mount can never sit under a read-write
    /// connect.
    pub fn mounts_read_only(self) -> bool {
        self.connects_read_only()
    }
}

impl Operation {
    /// How this run connects to its work-spec `repository` — THE answer, read by
    /// the mover's generic connect and by the controller wherever it mounts that
    /// repository read-only. Exhaustive, no `_`: a new operation cannot compile
    /// until it says how it opens the repository.
    ///
    /// A replication's DESTINATION and a seed's SOURCE are second repositories
    /// with their own access ([`SnapshotReplicateOp::SOURCE_ACCESS`] covers the
    /// replication source, which IS the work-spec repository;
    /// [`SeedOpSpec::SOURCE_ACCESS`] the seed source).
    pub fn repository_access(&self) -> RepositoryAccess {
        match self {
            // Restores only read: `snapshot list`/`restore`/`ls`/`show`.
            Operation::Restore(_) | Operation::PartialRestore(_) => RestoreOp::REPOSITORY_ACCESS,
            Operation::BrowseSession(_) => BrowseSessionOp::REPOSITORY_ACCESS,
            Operation::SnapshotReplicate(_) => SnapshotReplicateOp::SOURCE_ACCESS,
            Operation::BootstrapRepository(op) => op.repository_access(),
            // Writers: a snapshot (and its policy writes), deletes, pin rewrites,
            // maintenance, verify (connects read-write today), and `sync-to`'s
            // source connect.
            Operation::Snapshot(_)
            | Operation::SnapshotDelete(_)
            | Operation::SnapshotDeleteBatch(_)
            | Operation::Maintenance(_)
            | Operation::SnapshotPin(_)
            | Operation::Verify(_)
            | Operation::Replicate(_) => RepositoryAccess::ReadWrite,
        }
    }
}

/// The resolved kopia identity (`username@hostname:path`). Pinned by the
/// controller at admission and never re-derived (ADR §4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedIdentity {
    /// kopia username component.
    pub username: String,
    /// kopia hostname component.
    pub hostname: String,
    /// kopia source path component.
    pub source_path: String,
}

impl ResolvedIdentity {
    /// The full kopia source spec (`username@hostname:path`) for this identity.
    ///
    /// This is the exact form kopia records a snapshot under (via
    /// `snapshot create --override-source`) and the form `snapshot verify
    /// --sources` / `snapshot list --source` match against, so scoping a verify
    /// or list to this string targets precisely this policy's snapshots and no
    /// other identity sharing the repository (issue #250).
    pub fn source_spec(&self) -> String {
        format!("{}@{}:{}", self.username, self.hostname, self.source_path)
    }
}

/// A reference to the `Snapshot` or `Restore` CR whose `.status` the mover
/// PATCHes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetRef {
    /// The CR's `apiVersion` (e.g. `kopiur.home-operations.com/v1alpha1`).
    pub api_version: String,
    /// The CR kind (`Snapshot` or `Restore`).
    pub kind: String,
    /// The CR name.
    pub name: String,
    /// The CR namespace.
    pub namespace: String,
    /// For one claim of a fanned-out populator `Restore` (#443): the claiming
    /// PVC's NAME, which is the key this run's status belongs under
    /// (`status.claims.<claimKey>`).
    ///
    /// A populator `Restore` runs N concurrent movers, one per claiming PVC. If
    /// each wrote the top-level `status.phase`/`resolved`/`logTail`/`failure`
    /// they would clobber one another, and the controller's pinned-resolution
    /// read would hand claim B the snapshot claim A resolved. So a claim-scoped
    /// run nests its whole status body under its own map key — which a JSON
    /// merge patch merges rather than replaces — and OMITS `phase`, because the
    /// controller owns claim phase exactly as it owns the top-level one.
    ///
    /// Absent for every other run (backups, direct restores, maintenance, …),
    /// which keep writing the top-level status verbatim. `#[serde(default)]`, so
    /// a work spec written by an older controller still decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_key: Option<String>,
}

/// A summary of the hook plan the workload pod will execute. The mover does
/// *not* run hooks (ADR §4.8 — hooks run in the workload pod); it carries this
/// summary only for status/observability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookPlanSummary {
    /// Names of pre-hooks (executed by the controller in the workload pod).
    #[serde(default)]
    pub pre: Vec<String>,
    /// Names of post-hooks.
    #[serde(default)]
    pub post: Vec<String>,
}

/// Tunable options for the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoverOptions {
    /// How often (seconds) to PATCH progress to the CR status. ADR §4.13 uses
    /// ~5s; configurable here.
    #[serde(default = "default_progress_interval_secs")]
    pub progress_interval_secs: u64,
    /// Overall timeout (seconds) for the kopia operation; `None` = no timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_timeout_secs: Option<u64>,
}

fn default_progress_interval_secs() -> u64 {
    5
}

impl Default for MoverOptions {
    fn default() -> Self {
        MoverOptions {
            progress_interval_secs: default_progress_interval_secs(),
            operation_timeout_secs: None,
        }
    }
}

/// The full work spec the controller writes for one mover run.
///
/// This is the controller↔mover JSON contract (ADR §4.10): the controller
/// serializes it into a `ConfigMap`, the mover deserializes it from a mounted
/// file. It round-trips losslessly, and externally-tagged enums keep the wire
/// shape `{ "snapshot": {...} }` / `{ "filesystem": {...} }`:
///
/// ```
/// use std::collections::BTreeMap;
/// use kopiur_mover::workspec::*;
///
/// let spec = MoverWorkSpec {
///     version: 1,
///     operation: Operation::Snapshot(SnapshotOp {
///         stdin: None,
///         source_path: "/data".into(),
///         tags: BTreeMap::new(),
///         policy: Default::default(),
///         fail_fast: None,
///         upload_limit_mb: None,
///         description: None,
///         force_hash_percent: None,
///         create_extra_args: vec![],
///     }),
///     identity: ResolvedIdentity {
///         username: "mydb".into(),
///         hostname: "prod".into(),
///         source_path: "/data".into(),
///     },
///     repository: DirectConnect::Filesystem { path: "/repo".into() }.into(),
///     target_ref: TargetRef {
///         api_version: "kopiur.home-operations.com/v1alpha1".into(),
///         kind: "Snapshot".into(),
///         name: "mydb-20260601".into(),
///         namespace: "prod".into(),
///         claim_key: None,
///     },
///     hook_plan: HookPlanSummary::default(),
///     options: MoverOptions::default(),
///     cache: kopiur_kopia::CacheTuning::default(),
///     throttle: Default::default(),
/// };
///
/// // Round-trips through serde_json unchanged.
/// let json = serde_json::to_string(&spec).unwrap();
/// let back: MoverWorkSpec = serde_json::from_str(&json).unwrap();
/// assert_eq!(back, spec);
///
/// // Externally tagged on the wire (camelCase keys).
/// let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
/// assert_eq!(v["operation"]["snapshot"]["sourcePath"], "/data");
/// assert_eq!(v["repository"]["filesystem"]["path"], "/repo");
/// assert_eq!(spec.operation.kind_str(), "Snapshot");
/// ```
///
/// An operation that needs the repository's storage does not deserialize together with
/// a kopia server (see [`Operation::needs_storage`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
// `remote` makes the derived code inherent functions, which the trait implementations
// in `route` wrap with that check.
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct MoverWorkSpec {
    /// Schema version for forward compatibility.
    #[serde(default = "default_spec_version")]
    pub version: u32,
    /// The operation to perform.
    pub operation: Operation,
    /// The resolved kopia identity.
    pub identity: ResolvedIdentity,
    /// How to connect to the repository.
    pub repository: RepositoryConnect,
    /// The CR to PATCH status onto.
    pub target_ref: TargetRef,
    /// Hook plan summary (informational).
    #[serde(default)]
    pub hook_plan: HookPlanSummary,
    /// Run options.
    #[serde(default)]
    pub options: MoverOptions,
    /// kopia cache budgets applied when this mover connects to the repository
    /// (`--content-cache-size-mb` / `--metadata-cache-size-mb`). The controller
    /// resolves these from the repository's `cacheDefaults` overlaid by the run's
    /// `mover.cache`. Unset leaves kopia's defaults.
    #[serde(default)]
    pub cache: kopiur_kopia::CacheTuning,
    /// Repository throttle limits applied after connect (`kopia repository throttle
    /// set`) so a run doesn't saturate the link / hammer the object store. Resolved
    /// from the repository's `moverDefaults.throttle` (ADR-0005 §13(e)). All-`None`
    /// ⇒ the mover skips the throttle call (kopia keeps its current limits).
    #[serde(default, skip_serializing_if = "ThrottleSpec::is_empty")]
    pub throttle: ThrottleSpec,
}

fn default_spec_version() -> u32 {
    // v2: RestoreOp carries `source: RestoreSelection` (was a bare `snapshot_id`)
    // so object-store restores resolve "latest" in-Job. A work spec is written and
    // read by a single controller+mover image pair per Job, so v1 and v2 never mix
    // within one run — no cross-version deserializer is needed.
    2
}

#[cfg(test)]
mod tests;
