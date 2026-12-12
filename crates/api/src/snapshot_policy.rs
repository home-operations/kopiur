//! The `SnapshotPolicy` CRD — the *recipe*. Idempotent; runs nothing on its own.
//! ADR-0001 §3.3, ADR-0003 §4.8.

use crate::common::{
    CredentialProjection, DeletionPolicy, Identity, MoverSpec, RepositoryRef, Retention,
};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What to back up: sources, identity, retention, policy, hooks.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "SnapshotPolicy",
    plural = "snapshotpolicies",
    namespaced,
    status = "SnapshotPolicyStatus",
    shortname = "kopiasp",
    category = "kopiur",
    printcolumn = r#"{"name":"Repository","type":"string","jsonPath":".spec.repository.name"}"#,
    printcolumn = r#"{"name":"Repositories","type":"string","jsonPath":".status.repositorySummary"}"#,
    printcolumn = r#"{"name":"Last-Snapshot","type":"date","jsonPath":".status.lastSuccessfulSnapshot"}"#,
    printcolumn = r#"{"name":"Last-Verified","type":"date","jsonPath":".status.lastVerified"}"#,
    printcolumn = r#"{"name":"Suspended","type":"boolean","jsonPath":".spec.suspend"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
// §15: operator-authored spec-level CEL — exactly one of `repository` /
// `repositories` (apiserver + CI validation, complementing the shared
// validator's [`crate::validate::validate_backup_config`] check). Both are
// optional at the type level so old single-repo objects keep decoding; the
// integer-sum form matches the per-item `Source` rule's cheap-constant style.
#[schemars(extend("x-kubernetes-validations" = [{
    "rule": "(has(self.repository) ? 1 : 0) + (has(self.repositories) ? 1 : 0) == 1",
    "message": "exactly one of repository, repositories"
}]))]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPolicySpec {
    /// Discriminated reference to a `Repository` or `ClusterRepository`.
    /// Mutually exclusive with `repositories` (exactly one of the two is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// Multi-repository fan-out: every listed `Repository`/`ClusterRepository`
    /// receives its own independent backup of each source — one `Snapshot` CR +
    /// one mover Job per (source, repository) pair, so the captures are separate
    /// kopia snapshots, not copies of one another. Identity resolves per-repo
    /// under that repository's `identityDefaults`. Mutually exclusive with
    /// `repository` (exactly one of the two is set) AND with `hooks`: with N
    /// concurrent children the first finisher would run the thaw hook while the
    /// other N-1 movers still read — use a single-repo policy plus a
    /// `SnapshotReplication` when hooks are needed for a second target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(min = 1, max = 8))]
    pub repositories: Vec<RepositoryRef>,
    /// Identity overrides — what kopia records as `username@hostname:path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// What to back up (at least one source; webhook-enforced).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 100))]
    pub sources: Vec<Source>,
    /// How the source volume is captured before kopia reads it: `Snapshot` (default), `Direct`, or `Clone`.
    #[serde(default = "default_copy_method")]
    #[schemars(default = "default_copy_method")]
    pub copy_method: CopyMethod,
    /// `VolumeSnapshotClass` used when `copyMethod` snapshots/clones the source. Absent or
    /// empty both mean auto-select the default class for the source PVC's CSI driver, so a
    /// GitOps-templated value (Flux/Kustomize `${VAR}`) is safe when the variable is unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_snapshot_class_name: Option<String>,
    /// Staging knobs for `copyMethod: Snapshot`/`Clone` (e.g. how long to wait for
    /// the CSI capture to become ready before failing the backup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging: Option<StagingSpec>,
    /// Multi-PVC consistency grouping; `None` opts into independent per-PVC snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_group_by")]
    pub group_by: Option<GroupBy>,
    /// GFS retention, enforced by the operator pruning `Snapshot` CRs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
    /// Default `deletionPolicy` for `Snapshot` CRs created against this config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "recipe_default_deletion_policy")]
    pub default_deletion_policy: Option<DeletionPolicy>,
    /// Compression algorithm + per-extension opt-outs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<Compression>,
    /// Paths/patterns kopia should skip while snapshotting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Files>,
    /// Escape hatch for `kopia policy set` flags not yet modeled. The original
    /// spelling of `kopiaArgs.policySet`; set one or the other, not both. A flag
    /// Kopiur models, owns or forbids is refused at admission (a stored object
    /// carrying one keeps running and reports an `UnsupportedKopiaArgs` condition).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    /// Per-command escape hatch for kopia flags Kopiur does not model yet, appended
    /// to the named command. Only flags kopia's table marks unmodeled or
    /// log-only are accepted; anything Kopiur models (use the field), owns or
    /// forbids is refused at admission with the reason and the field to use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kopia_args: Option<KopiaArgs>,
    /// Backup-side error handling: let a snapshot complete-with-errors instead of failing outright.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_handling: Option<ErrorHandling>,
    /// Upload parallelism (kopia's `--max-parallel-snapshots` / `--max-parallel-file-reads`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<Upload>,
    /// First-class backup verification; opt-in (absent ⇒ no verification runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    /// Named CEL preconditions evaluated before each backup run; opt-in (absent ⇒
    /// no preflight). A failing check holds the `Snapshot` in `Pending`
    /// (`PreflightFailed`) and, after `timeout`, fails it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<crate::preflight::PreflightSpec>,
    /// Pause this recipe declaratively (schedules and reconcile skip a suspended policy).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspend: bool,
    /// Pre/post snapshot hooks that run in the workload, not the mover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Hooks>,
    /// Per-recipe mover overrides (resources, cache, security context, placement).
    /// Placement (`nodeSelector`/`tolerations`/`affinity`) applies to this
    /// policy's backup movers AND its verification pods; under
    /// `execution.mode: Central` recipe `tolerations` are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
    /// Opt-in credential-Secret projection into each backup mover's namespace (default off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<CredentialProjection>,
    /// Deletion semantics for the `Snapshot` CRs carrying this recipe's config label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion: Option<PolicyDeletionSpec>,
    /// Per-policy override of automatic adoption for discovered snapshots whose
    /// resolved identity matches this recipe; absent inherits the repository's
    /// `catalog.adoption` (see [`effective_adoption`](crate::common::effective_adoption)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption: Option<crate::common::SnapshotAdoption>,
    /// Whether this policy's `Ready` condition also reflects how its runs turn
    /// out. Absent means `mode: Reconciled` (runs are reported on the
    /// `LastRunSucceeded` condition but never make the policy un-Ready). Set
    /// `mode: RunOutcome` when a GitOps health check should gate on this
    /// policy's backups actually succeeding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<crate::common::PolicyReadinessSpec>,
    /// GitOps manual trigger: setting `trigger.manual` to a new value runs the
    /// policy once, without a `SnapshotSchedule` or a CLI call. Absent by
    /// default (no trigger). Use it to take a backup as part of a GitOps change
    /// (e.g. before an upgrade) and wait on the result through the policy's
    /// conditions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<TriggerSpec>,
}

/// schemars default for `PvcSnapshotPolicy::default_deletion_policy` — `Delete`,
/// the deletion policy produced `Snapshot` CRs inherit. Returns the field's
/// `Option` type so schemars emits the schema `default:`.
fn recipe_default_deletion_policy() -> Option<crate::common::DeletionPolicy> {
    Some(crate::common::DeletionPolicy::Delete)
}

mod capture;
mod deletion;
mod hooks;
mod kopia_policy;
mod repositories;
mod source;
mod status;
mod trigger;
mod verification;

pub use capture::{CopyMethod, GroupBy, StagingSpec};
use capture::{default_copy_method, default_group_by};
pub use deletion::{PolicyDeletionSpec, effective_on_policy_delete};
pub use hooks::{Hook, Hooks, HttpHeader, HttpRequestHook, RunJobHook, WorkloadExecHook};
pub use kopia_policy::{
    Compression, ErrorHandling, Files, KopiaArgs, Upload, default_ignore_rules,
};
pub use repositories::{
    PolicyRepositories, is_multi_repo, policy_repositories, repository_refs,
    select_restore_repository, single_repository_ref,
};
#[cfg(test)]
use source::default_stream_timeout;
pub use source::{
    NamespaceSelector, PvcSelector, PvcSource, STREAM_SOURCE_ROOT, Source, SourcePathStrategy,
    SourceShape, StreamExec, StreamSource, source_mutates_live_volume, source_read_only,
    source_shape, stream_source_path,
};
pub use status::{
    AdoptionSummary, CellOutcome, PolicyCacheStatus, PolicyRunOutcome, RepoVerification,
    ResolvedPolicy, ResolvedPolicyRepository, ResolvedPolicySource, RetentionSummary,
    SnapshotPolicyStatus,
};
pub use trigger::{OnNoSources, TriggerConcurrency, TriggerPhase, TriggerSpec, TriggerStatus};
pub use verification::{DeepVerification, QuickVerification, Verification};
mod overlap_identities;
pub use overlap_identities::{expand_per_source, pinned_identities_for};
#[cfg(test)]
mod tests;
