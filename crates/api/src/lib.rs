#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

pub mod backend;
pub mod cluster_repository;
pub mod common;
pub mod consts;
pub mod maintenance;
pub mod repository;
pub mod repository_replication;
pub mod restore;
pub mod seed;
pub mod server;
pub mod snapshot;
pub mod snapshot_policy;
pub mod snapshot_replication;
pub mod snapshot_schedule;

// Shared pure-logic modules (no controller-runtime deps). The webhook and the
// controller both import these, so validation/resolution behavior is identical
// across the two call sites (ADR §5.1, SKILL "one validator, two callers").
pub mod creds;
pub mod duration;
pub mod env;
pub mod error;
pub mod expand;
pub mod gates;
pub mod identity;
pub mod invariants;
pub mod jitter;
pub mod kopia_flags;
pub mod message;
pub mod naming;
pub mod preflight;
pub mod recorded;
pub mod retention;
pub mod schema;
pub mod secctx_compat;
pub mod success_expr;
pub mod validate;

pub use backend::{
    Backend, BackendRef, DirectBackend, KopiaServerBackend, NfsVolume, PvcVolume, RepoVolume,
};
pub use cluster_repository::{
    AllowedNamespaces, ClusterRepoCredentialProjection, ClusterRepository, ClusterRepositorySpec,
    ClusterRepositoryStatus, ExecutionMode, ExecutionSpec,
};
pub use common::{
    CacheDefaults, CacheVolumeMode, CronSpec, DeletionPolicy, IdentityDefaults,
    InheritSecurityContextFrom, MoverDefaults, NamespaceDeletePolicy, ObjectRef, PhaseLabel,
    PodSelector, PolicyRef, PvcConsumerInherit, ReplicationManualRunPhase,
    ReplicationManualRunStatus, ResolvedMover, SourceColocation, SourceColocationMode,
    effective_run_as_group, effective_run_as_user, hardened_security_context, merge_context_pair,
    merge_pod_security_context, merge_resources, merge_security_context, parse_run_requested_at,
    resolve_mover,
};
pub use maintenance::{
    LeaseAction, Maintenance, MaintenanceSchedule, MaintenanceSpec, MaintenanceStatus,
    ManualRunMode, ManualRunPhase, ManualRunStatus, Ownership, RepositoryMaintenanceSpec,
    TakeoverPolicy, default_maintenance_schedule, kopia_lease_identity, kopia_owner_for_lease,
    lease_action, lease_held_by_other, managed_lease, parse_run_annotations,
};
pub use repository::{
    ProbeOnFailure, Repository, RepositoryPhase, RepositoryRoute, RepositorySpec, RepositoryStatus,
};
pub use repository_replication::{
    RepositoryReplication, RepositoryReplicationPhase, RepositoryReplicationSpec,
    RepositoryReplicationStatus,
};
pub use restore::{
    OnMissingSnapshot, OnRepositoryUnavailable, PathSelection, PopulatorTarget,
    RepositoryOutagePolicy, RepositoryRetry, ResolutionOutcome, ResolvedRepositoryRetry, Restore,
    RestoreClaimPhase, RestoreClaimStatus, RestoreExecutionStatus, RestorePhase,
    RestoreRetryStatus, RestoreSource, RestoreSpec, RestoreStatus, RestoreTarget, RetryBackoff,
    RetryFailure, repository_outage_policy,
};
pub use seed::{
    SeedMigrateOptions, SeedMode, SeedSource, SeedSpec, SeedStatus, SeedSyncOptions,
    seed_active_deadline_seconds, seed_armed, seed_backend, seed_repository_ref,
};
pub use server::{
    ClusterServerSpec, ServerAuth, ServerService, ServerSpec, ServerStatus, ServiceType,
};
pub use snapshot::{
    Origin, PvcTargetRef, Snapshot, SnapshotPhase, SnapshotSourceGroup, SnapshotSourceRef,
    SnapshotSourceTarget, SnapshotSpec, SnapshotStats, SnapshotStatus, SnapshotTiming,
    StagedSources,
};
pub use snapshot_policy::{
    CopyMethod, DeepVerification, GroupBy, Hook, PolicyRepositories, SnapshotPolicy,
    SnapshotPolicySpec, SnapshotPolicyStatus, SourcePathStrategy, SourceShape, StagingSpec,
    StreamExec, StreamSource, Verification, is_multi_repo, policy_repositories, repository_refs,
    single_repository_ref, source_shape, stream_source_path,
};
pub use snapshot_replication::{
    IdentityMatcher, IdentitySelection, MigrateOptions, MirrorSourcePruning, NoPruning,
    PolicyCopyMode, Pruning, SelectionSpec, SnapshotReplication, SnapshotReplicationPhase,
    SnapshotReplicationRunStats, SnapshotReplicationSpec, SnapshotReplicationStatus,
    component_glob_matches, validate_component_glob,
};
pub use snapshot_schedule::{
    ConcurrencyPolicy, ScheduleRunOutcome, ScheduleSpec, SnapshotSchedule, SnapshotScheduleSpec,
    SnapshotScheduleStatus,
};

// Shared logic re-exports.
pub use duration::{parse_go_duration, render_go_duration, resolve_timeout};
pub use error::{
    ExprError, IdentityError, KopiaServerError, PolicyError, ReplicationError, RepositoryError,
    RestoreError, RouteError, ScheduleError, SeedError, ServerAccessError, SnapshotError,
    StorageOnlyConsumer, StorageOnlyField, ValidationError, ValidationResult,
};
pub use gates::{GateScope, GateSeverity, STRUCTURAL_GATES, StructuralGate};
pub use identity::{
    HostClass, IdentityInputs, RecordedIdentity, RecordedLookup, classify_hostname,
    identity_string, policy_identity_of, resolve_identity, validate_identity_expr,
};
pub use jitter::{offset as jitter_offset, substitute_h};
pub use message::{Diagnostic, message_shape_issue};
pub use preflight::{
    PreflightCheck, PreflightInputs, PreflightSpec, eval_preflight_expr, validate_preflight_expr,
};
pub use recorded::{
    KOPIUR_META_SCHEMA_V1, KOPIUR_META_TAG, MetaTagDecode, RecordedSnapshotMeta, RecordedSrc,
    decode_meta_tag, encode_meta_tag,
};
pub use retention::{
    KeptSet, SnapshotLike, SnapshotRetentionView, retention_buckets, retention_group_key,
    retention_view, select_kept,
};
pub use success_expr::{
    RestoredStats, SuccessExprInputs, VerifyStats, eval_success_expr, validate_success_expr,
};

/// The CRD API group for all kopiur resources.
pub const GROUP: &str = "kopiur.home-operations.com";
/// The current (and only, per ADR §8) API version.
pub const VERSION: &str = "v1alpha1";

/// Shared test helper: parse a YAML manifest the way the cluster does
/// (YAML → JSON value → typed), reused by every CRD module's round-trip tests.
///
/// `kubectl` converts YAML to JSON before sending to the API server, and `kube`
/// (de)serializes exclusively via `serde_json`. Going straight from YAML into a
/// typed value would exercise the YAML library's own enum handling instead (the
/// old `serde_yaml` used non-standard `!Variant` tags), which the real wire format
/// never sees — so this is the representative path.
///
/// Enable the `testutil` feature to reach it from another crate's tests — it is
/// test support only, and pulls `serde-saphyr` in with it.
#[cfg(any(test, feature = "testutil"))]
pub mod testutil {
    /// Parse a YAML manifest the way the cluster does: YAML → JSON value →
    /// typed. Panics on either step, which is what a test wants.
    pub fn from_yaml<T: serde::de::DeserializeOwned>(yaml: &str) -> T {
        let value: serde_json::Value = serde_saphyr::from_str(yaml).expect("yaml -> json value");
        serde_json::from_value(value).expect("json value -> typed")
    }
}

#[cfg(test)]
mod roundtrip_tests;
