//! `Repository.status` (shared shape with `ClusterRepository`) — observed state,
//! health, storage stats, and catalog coverage.

use super::{ObservedRepositoryParameters, RepositoryPhase};
use crate::seed::SeedStatus;
use crate::server::ServerStatus;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Observed state of a `Repository`, carrying resolved values pinned by the reconciler.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryStatus {
    /// Current lifecycle phase.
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
    /// Repository size and snapshot counts from the last catalog scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_stats: Option<StorageStats>,
    /// Catalog-materialization status (how many discovered `Snapshot`s, last refresh).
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

/// Backend health-probe state, shared by `Repository` and `ClusterRepository`.
/// Pinned by the reconciler when `spec.health.probe` is enabled so the next
/// reconcile can tell whether a probe is due and how many consecutive failures
/// have accrued (the debounce that keeps a transient blip from raising the loud
/// `RepositoryVanished` / `BackendReachable=False` condition).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryHealthStatus {
    /// RFC 3339 timestamp of the last completed probe (success or failure); drives
    /// the `health_probe_due` timer so the probe re-fires on cadence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_probe_at: Option<String>,
    /// RFC 3339 timestamp of the last *successful* probe (backend reachable, repo present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_healthy_at: Option<String>,
    /// Consecutive failing probes accrued; reset to zero on any success. The loud
    /// condition is raised only once this reaches the failure threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consecutive_probe_failures: Option<i64>,
    /// RFC 3339 timestamp of the first failure in the current failing streak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_failure_at: Option<String>,
    /// RFC 3339 timestamp at which the last backend health probe was *launched*
    /// (the bootstrap Job created for it), cleared when its result is finalized.
    ///
    /// This is the **launch-side** rate limit, and it is what makes the probe
    /// terminate. `lastProbeAt` is written only at *finalize*, so gating the
    /// launch on that alone recycles the bootstrap Job forever: the gate destroys
    /// every Job whose completion would have cleared it (#273). Never compared
    /// against `lastProbeAt` — see `kopiur_controller::health::probe_action`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_attempt_at: Option<String>,
    /// Behind a kopia server: what the last failed connect used. When one of these
    /// changes, the next connect does not wait for the retry backoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failed_connect: Option<ServerConnectInputs>,
    /// Behind a kopia server: RFC 3339 timestamp of the last connect that was started
    /// early because one of its inputs had changed. The next early one waits two minutes
    /// from here, so a Secret that something rewrites all the time does not cause a login
    /// each time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_early_connect_at: Option<String>,
}

/// What decides whether a kopia server lets a repository in, as one connect used it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerConnectInputs {
    /// The server's URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `resourceVersion` of the Secret with the login's password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_version: Option<String>,
    /// A hash of the CA bundle, if the repository trusts one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle_hash: Option<String>,
}

/// Aggregate repository storage figures from the last catalog scan.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageStats {
    /// Total COMPLETE snapshots present in the repository (across all
    /// identities). Incomplete checkpoints an interrupted `kopia snapshot
    /// create` left behind are not snapshots and are not counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_count: Option<i64>,
    /// Human-readable total on-disk size (e.g. `412Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size: Option<String>,
    /// Logical bytes under management (the integer form of `total_size`): the sum,
    /// over each distinct snapshot source, of the most-recent snapshot's logical
    /// size. Exposed to backup preflight as `repository.sizeBytes`. This is
    /// repository *total size*, not backend free space (object stores don't report
    /// remaining capacity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size_bytes: Option<i64>,
    /// RFC 3339 timestamp these stats were last observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_observed_at: Option<String>,
    /// Number of content-index blobs (`kopia index list`): the freshest count
    /// available, from either the last bootstrap or the recount a maintenance
    /// run takes right after compacting. `indexBlobCountAt` says when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_blob_count: Option<i64>,
    /// RFC3339 instant `indexBlobCount` was observed.
    ///
    /// Distinct from `lastObservedAt` (the catalog scan's timestamp) and from
    /// `status.health.lastProbeAt` (the backend probe's): the index-blob count
    /// has its own writers, and this is what lets the reconciler decide whether
    /// a post-maintenance recount is fresher than the bootstrap's own count.
    /// Without it the two observations were incomparable, so the
    /// `IndexBlobHealth` warning could only ever quote the bootstrap figure —
    /// which is pre-compaction, and stayed pre-compaction until the next
    /// bootstrap ran (#458).
    ///
    /// The two writers mean subtly different things, deliberately. A bootstrap
    /// stamps "when this count was FIRST seen at this value", reusing the
    /// previous stamp while the number is unchanged — that arm re-observes on
    /// every reconcile, and a stamp that always moved would make the status
    /// always-changed and the reconcile a hot loop. A post-maintenance recount
    /// always carries its own instant, because it is a distinct observation
    /// taken at a known time and its whole purpose is to be comparable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_blob_count_at: Option<String>,
}

/// Status of catalog materialization for `origin: discovered` `Snapshot` CRs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CatalogStatus {
    /// How many `Snapshot` CRs were materialized from the catalog scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_backup_count: Option<i64>,
    /// RFC 3339 timestamp of the last catalog refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh_at: Option<String>,
    /// Snapshots in the last complete listing classified as another cluster's
    /// (see `catalog.foreignSnapshots`); never materialized under `Ignore`.
    /// As of `catalog.lastRefreshAt` — enable `periodicRefresh` to keep it
    /// current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign_snapshot_count: Option<i64>,
    /// The RFC3339 token VALUE of the `kopiur.home-operations.com/catalog-scan-requested-at`
    /// annotation last honored by a completed catalog scan. Compared by
    /// **equality** against the live annotation to decide whether a requested
    /// on-demand scan is still pending — deliberately NOT a timestamp comparison
    /// against `lastRefreshAt` (a periodic refresh completing after the request
    /// was made would otherwise look like it honored the request even though it
    /// started before the annotation was set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_request_honored: Option<String>,
    /// RFC 3339 timestamp of the last bootstrap/scan attempt initiated BECAUSE OF
    /// a pending `catalog-scan-requested-at` token (i.e. the token arm was the
    /// reason the attempt fired). Used only to rate-limit token-driven attempts
    /// on a Ready-but-unreachable repository — it is never compared against the
    /// token for retirement (that's `scanRequestHonored`, by equality).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_request_attempt_at: Option<String>,
    /// How much of the repository the last catalog scan could see, as of
    /// `lastRefreshAt`. `Complete`: the listing covered every snapshot.
    /// `Capped`: only the newest window was materialized, but rows whose
    /// snapshots were deleted repository-side still expire. `Partial`: the
    /// window was capped AND membership was unknown (a mover older than the
    /// controller, or a repository beyond the membership digest's ceiling), so
    /// such stale rows are kept; `catalog.retain.maxAgeDays` still bounds them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<CatalogCoverage>,
}

/// How much of the repository a catalog scan could see (issue #476). See
/// [`CatalogStatus::coverage`].
///
/// ```
/// use kopiur_api::repository::CatalogCoverage;
///
/// assert_eq!(serde_json::to_value(CatalogCoverage::Partial).unwrap(), "Partial");
/// let c: CatalogCoverage = serde_json::from_value(serde_json::json!("Sampled")).unwrap();
/// assert_eq!(c, CatalogCoverage::Unknown("Sampled".into()));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogCoverage {
    /// The listing held every snapshot: stale rows expire, retain applies.
    Complete,
    /// The materialized window was capped, but the scan knew every listed id,
    /// so rows whose snapshots were deleted repository-side still expire.
    Capped,
    /// The window was capped and membership was unknown: rows whose snapshots
    /// were deleted repository-side are NOT expired (`retain.maxAgeDays` still
    /// applies to rows outside the window; `perIdentity` only to the window).
    Partial,
    /// A value this build does not recognize (newer operator). Decode-compat
    /// only — hidden from the CRD schema, never produced by this build.
    Unknown(String),
}

crate::common::phase_serde!(
    CatalogCoverage,
    "How much of the repository a catalog scan could see."
);

impl crate::common::PhaseLabel for CatalogCoverage {
    const ALL: &'static [Self] = &[Self::Complete, Self::Capped, Self::Partial];
    fn label(&self) -> &str {
        match self {
            Self::Complete => "Complete",
            Self::Capped => "Capped",
            Self::Partial => "Partial",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}
