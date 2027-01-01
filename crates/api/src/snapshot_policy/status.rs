//! `SnapshotPolicy.status` — observed state, the admission-pinned resolution,
//! and the retention/adoption/verification summaries.

use crate::common::{RepositoryRef, ResolvedIdentity, RunVerdict};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Observed state of a `SnapshotPolicy`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPolicyStatus {
    /// `metadata.generation` last reconciled, for staleness detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// What would be passed to kopia — pinned at admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedPolicy>,
    /// Summary of GFS retention pruning against this config's `Snapshot` CRs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionSummary>,
    /// Summary of automatic adoption of discovered snapshots into this recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption: Option<AdoptionSummary>,
    /// RFC3339 timestamp of the most recent successful child `Snapshot` from this recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_successful_snapshot: Option<String>,
    /// RFC3339 timestamp of the most recent successful verification (any tier).
    ///
    /// Verification runs once per (repository x source) cell: a
    /// `spec.repositories` fan-out adds the repository dimension, and a
    /// `pvcSelector` source adds one cell per matched PVC (each has its own
    /// kopia source path, so each needs its own verification).
    ///
    /// * one repository AND a non-selector source (`pvc`/`nfs`): stamped
    ///   directly by the verify mover, exactly as before;
    /// * otherwise — a `spec.repositories` fan-out, or ANY `pvcSelector` source
    ///   (including one currently matching a single PVC): computed by the
    ///   controller as the MINIMUM across the CURRENT cells ("everything is
    ///   verified as of T"), and absent until EVERY current cell has verified at
    ///   least once — a partially verified policy must not display a reassuring
    ///   timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
    /// Per-repository verification records for a multi-repository policy
    /// (#368): one entry per CURRENT `spec.repositories` member, maintained by
    /// the controller (single writer — entries for repositories no longer in
    /// the spec are pruned). Empty (elided) for the single-repo shape, whose
    /// wire stays byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification: Vec<RepoVerification>,
    /// Internal write channel for per-cell verification: RFC3339 markers keyed
    /// by the (repository x source) cell a verify run covered.
    ///
    /// Key shapes, where the repository segment is the normalized repository
    /// key ([`repo_key`](crate::common::repo_key)) and the member segment is a
    /// stable 12-hex tag over the matched PVC's derived kopia source path:
    ///
    /// * `<repository>` — a `spec.repositories` fan-out with a single source;
    /// * `<repository>#<member>` — a fan-out over both dimensions;
    /// * `#<member>` — one repository, a `pvcSelector` source (the repository
    ///   segment is empty).
    ///
    /// `#` is the separator because a repository key cannot contain one.
    ///
    /// Each verify mover merge-patches ONLY its own key — a JSON merge patch
    /// merges map keys, so concurrent cells can never clobber one another (a
    /// Vec would be replaced wholesale). The controller folds these into
    /// `verification` and `lastVerified` on its next pass and prunes keys whose
    /// repository or matched PVC is gone. Not written when the policy targets
    /// one repository with a non-selector source, whose wire stays
    /// byte-identical; a `pvcSelector` source always uses this map, even while
    /// it matches a single PVC.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub verification_stamps: std::collections::BTreeMap<String, String>,
    /// Human-readable summary of the policy's repository target(s) for the
    /// `Repositories` print column: the comma-joined repository names (the one
    /// name for the single-repo shape), capped near a kubectl column width
    /// with a `+N` overflow marker. Written by the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_summary: Option<String>,
    /// State of this recipe's persistent mover-cache PVCs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<PolicyCacheStatus>,
    /// The run requested by the most recent `spec.trigger.manual` token: which
    /// token, its phase, and the `Snapshot`s it created. Absent until a token is
    /// first set; kept as history when the token is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<super::TriggerStatus>,
    /// The latest completed run of every current (repository x source) cell,
    /// which `LastRunSucceeded` (and, under `readiness.mode: RunOutcome`,
    /// `Ready`) are derived from. Maintained by the controller; cells no longer
    /// in the policy are pruned. Absent until a run completes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_outcome: Option<PolicyRunOutcome>,
    /// Standard Kubernetes conditions (e.g. `RepositoryReachable`, `GroupSnapshotSupported`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}

/// The persisted per-cell run verdicts of a `SnapshotPolicy`
/// (`status.runOutcome`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyRunOutcome {
    /// One entry per current (repository x source) cell that has completed at
    /// least one counted run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cells: Vec<CellOutcome>,
    /// RFC3339 instant of the last fold pass that DECIDED the policy's live
    /// cell set (a pass whose `pvcSelector` matched nothing, or whose members
    /// could not be resolved, leaves it untouched). A `Failed` `Snapshot` that
    /// finished at or before this instant and whose cell is not in `cells` was
    /// seen by a decided fold that found its cell gone, so failure-history
    /// pruning no longer has to wait for that cell to record it. Maintained
    /// by the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folded_at: Option<String>,
}

/// The latest completed run of one (repository x source) cell.
///
/// Folded monotonically: an entry only ever advances to a strictly newer
/// completed run, so a controller restart or retention pruning the failed
/// `Snapshot` never heals a recorded failure.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CellOutcome {
    /// The cell this entry covers, keyed the same way as
    /// `verificationStamps` (repository key and/or matched-PVC member).
    pub key: String,
    /// RFC3339 instant the cell's latest counted run finished.
    pub last_terminal_at: String,
    /// How that run turned out.
    pub verdict: RunVerdict,
    /// Back-to-back failed runs of this cell; `0` after a success. Compared
    /// against `spec.readiness.failureThreshold`.
    pub consecutive_failures: u32,
    /// Name of the `Snapshot` that run produced.
    pub snapshot: String,
}

/// State of a `SnapshotPolicy`'s persistent mover-cache PVCs
/// (`status.cache`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyCacheStatus {
    /// The value of the `kopiur.home-operations.com/cache-reset-requested-at`
    /// annotation the controller last acted on: it deleted this recipe's
    /// persistent cache PVCs for that request. A request is honored once, so
    /// the annotation can stay on the object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_request_honored: Option<String>,
}

/// One repository's verification record on a multi-repository policy
/// (`status.verification`). Entry-keyed by the (normalized) repository ref so
/// per-repo verify results never collapse into one flat timestamp.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoVerification {
    /// The repository this record covers, normalized
    /// ([`normalized_repository_ref`](crate::common::normalized_repository_ref))
    /// so it re-resolves from anywhere.
    pub repository: RepositoryRef,
    /// RFC3339 timestamp of the most recent successful verification (any tier)
    /// against THIS repository; absent until its first successful verify.
    ///
    /// When the policy's source is a `pvcSelector`, this is the MINIMUM across
    /// that repository's matched PVCs, and absent until every one of them has
    /// verified — a repository whose volumes are only partly verified must not
    /// look fully verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
}

/// The recipe as kopia would see it, pinned at admission and never re-rendered.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolicy {
    /// The resolved `username@hostname` identity the policy goes by. Through a kopia
    /// server with `snapshotIdentity: Login`, kopia records the login instead and
    /// keeps this identity in the path; `Snapshot.status.snapshot.identity` shows
    /// that name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ResolvedIdentity>,
    /// The concrete PVCs + source paths after selector expansion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ResolvedPolicySource>,
    /// Per-repository resolution for a MULTI-repository policy
    /// (`spec.repositories`): one entry per member, each carrying the identity
    /// resolved under THAT repository's `identityDefaults` (the unit of
    /// identity is the `(repository, identity)` pair — N members means N
    /// independent kopia lineages). Empty — and elided from the wire — for the
    /// classic single-repo shape, whose resolution stays in the top-level
    /// `identity`/`sources` fields exactly as before this field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<ResolvedPolicyRepository>,
}

/// One member repository's resolution within a multi-repository policy: which
/// repository, and what kopia identity this policy resolves to **under that
/// repository's `identityDefaults`**. Consumed by the admission fork guard as
/// the per-repo baseline (`repo_key` → previously-resolved identity), so an
/// edit that would re-identify ONE member's lineage is caught even though the
/// other members are unaffected.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolicyRepository {
    /// The member repository this entry resolves for (by value, as listed in
    /// `spec.repositories`).
    pub repository: RepositoryRef,
    /// The `username@hostname` identity the policy goes by under this repository's
    /// `identityDefaults` (not a kopia server login it may be recorded under); absent when it could not be resolved (the guard
    /// treats an absent baseline as "no baseline" and degrades to allow for
    /// that member only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ResolvedIdentity>,
}

/// One resolved source — a concrete PVC and the path kopia records for it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolicySource {
    /// `namespace/name` of the PVC, as kopia sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc: Option<String>,
    /// The policy's source path for this PVC, which kopia records as it is, except
    /// through a kopia server with `snapshotIdentity: Login`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

/// Summary of the most recent GFS retention prune for a `SnapshotPolicy`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionSummary {
    /// CRs currently inside the GFS window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_snapshot_count: Option<i64>,
    /// RFC3339 timestamp of the last prune pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prune_at: Option<String>,
    /// Number of `Snapshot` CRs deleted by the last prune pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prune_deleted: Option<i64>,
}

/// Summary of the most recent automatic adoption pass for a `SnapshotPolicy` —
/// discovered snapshots whose resolved identity matched this recipe and were
/// re-attached (see `Origin::Adopted`), plus an on-demand re-scan request/ack
/// pair mirroring the repository-level `catalog-scan-requested-at` annotation
/// contract.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdoptionSummary {
    /// RFC3339 timestamp of the last adoption pass that adopted at least one snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_adoption_at: Option<String>,
    /// Number of discovered `Snapshot` CRs adopted by the last adoption pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_adopted_count: Option<u32>,
    /// Running total of `Snapshot` CRs ever adopted into this recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_adopted: Option<u64>,
    /// Identity-matching discovered snapshots the last adoption pass left
    /// discovered because `spec.retention` would prune them immediately under
    /// the effective `deletionPolicy` (`Retain`/`Orphan` — a CR-only prune that
    /// would re-discover and re-adopt forever). `0`/absent when nothing was
    /// withheld. See the `AdoptionSkippedByRetention` event for the levers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_by_retention: Option<u32>,
    /// Discovered snapshots whose kopia identity matched this policy at the most
    /// recent adoption pass, counted BEFORE the own-id and retention filters —
    /// so it reads "history relevant to me exists in the catalog", independent
    /// of whether that pass adopted anything. A multi-repository policy SUMS
    /// this across the ready repositories of the pass. `0` together with
    /// `lastScanUnmatched: 0` means the catalog was empty at that pass; absent
    /// means no adoption pass has run yet. Neutral inventory, not a verdict:
    /// `0` matched beside a non-zero `lastScanUnmatched` is the ordinary shape
    /// of a new policy on a shared repository, and is also what a
    /// post-disaster-recovery identity mismatch looks like — compare
    /// `status.resolved.identity` with the pre-disaster configuration to tell
    /// them apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_matched: Option<u32>,
    /// Discovered snapshots the most recent adoption pass saw that did NOT match
    /// this policy's identity (other policies' or other clusters' history in a
    /// shared repository). Same counting rules as `lastScanMatched`: pre-filter,
    /// summed across a multi-repository policy's ready repositories, `0`/`0`
    /// for an empty catalog, absent when no pass has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_unmatched: Option<u32>,
    /// RFC3339 token echoing an in-flight on-demand adoption scan request for
    /// this policy's identity; cleared once honored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_requested_at: Option<String>,
    /// The resolved kopia identity the requested scan was scoped to, pinned at
    /// request time so a later identity-changing edit can't retarget an
    /// in-flight scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_requested_identity: Option<String>,
}
