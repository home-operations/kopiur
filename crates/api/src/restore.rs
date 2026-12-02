//! The `Restore` CRD — a restore from a snapshot/identity to a PVC, or a passive
//! populator source. ADR-0001 §3.6, ADR-0003 §4.6.

use crate::common::{CredentialProjection, FailurePolicy, MoverSpec, RepositoryRef};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A restore operation from a snapshot/identity into a PVC, or a passive populator source.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "Restore",
    namespaced,
    status = "RestoreStatus",
    shortname = "kopiarestore",
    category = "kopiur",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Source","type":"string","jsonPath":".status.sourceKind"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
// §15: operator-authored CEL in the CRD schema — exactly one of
// target.pvc/target.pvcRef/target.populator/target.streamExec. Validates in the
// apiserver + CI (`kubeconform`), complementing the webhook. `target` is required so
// `has(self.target)` is always true; the rule counts the present sub-keys.
//
// MUST list every `RestoreTarget` variant. The Rust enum being exhaustive does NOT
// keep this in step — a variant added there but not here is rejected by the API
// SERVER before the webhook or any reconciler ever sees it, with a message naming
// only the old variants. (That is exactly how `streamExec` first failed on a real
// cluster.) `restore_target_cel_rule_lists_every_variant` is the guard.
#[schemars(extend("x-kubernetes-validations" = [{
    "rule": "[has(self.target.pvc), has(self.target.pvcRef), has(self.target.populator), has(self.target.streamExec)].filter(x, x).size() == 1",
    "message": "exactly one of target.pvc, target.pvcRef, target.populator, target.streamExec"
}]))]
#[serde(rename_all = "camelCase")]
/// Desired state of a Restore: where to read from, where to write to, and how to behave when the snapshot is missing.
pub struct RestoreSpec {
    /// The repository to read from; derived from `source` when omitted, required only with `source.identity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// Where to read data from (snapshotRef, fromPolicy, or identity).
    pub source: RestoreSource,
    /// Where to write the restored data (pvc, pvcRef, or populator).
    pub target: RestoreTarget,
    /// kopia restore behavior (file deletion, permission/atomicity handling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<RestoreOptions>,
    /// Restore only some paths out of the snapshot instead of its whole root —
    /// a partial restore (e.g. bring back one deleted file into a live, shared
    /// PVC). Absent restores everything. Not allowed with `target.streamExec`,
    /// which already selects exactly one file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<PathSelection>,
    /// What to do when the referenced snapshot doesn't exist yet, and how long to wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<RestorePolicy>,
    /// Opt-in copying of the repository's credential Secret(s) into the mover's namespace (default off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<CredentialProjection>,
    /// Per-run mover overrides for this restore's Job (resources, cache, `securityContext`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
    /// Mover `Job` retry/deadline limits (`backoffLimit`, `activeDeadlineSeconds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<FailurePolicy>,
}

mod options;
mod phase;
mod policy;
mod source;
mod status;
mod target;

pub use options::{PathSelection, RestoreOptions};
pub use phase::{RestoreClaimPhase, RestorePhase};
pub use policy::{
    DEFAULT_REPOSITORY_RETRY_INITIAL, DEFAULT_REPOSITORY_RETRY_MAX, OnMissingSnapshot,
    OnRepositoryUnavailable, RepositoryOutagePolicy, RepositoryRetry, ResolvedRepositoryRetry,
    RestorePolicy, RetryBackoff, repository_outage_policy,
};
pub use source::{FromPolicy, IdentitySource, RestoreSource};
pub use status::{
    ResolutionOutcome, ResolvedRestore, RestoreClaimStatus, RestoreExecutionStatus,
    RestoreProgress, RestoreRetryStatus, RestoreStatus, RestoreTargetStatus, RestoreTiming,
    RetryFailure,
};
pub use target::{PopulatorTarget, PvcTemplate, RestoreTarget, StreamExecTarget};
#[cfg(test)]
mod tests;

#[cfg(test)]
mod cel_guard_tests;
