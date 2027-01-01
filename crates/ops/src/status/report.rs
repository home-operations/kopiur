//! The [`StatusReport`] and its per-section rows — what a renderer draws.

use kopiur_api::SnapshotReplicationRunStats;
use kopiur_api::repository::CatalogCoverage;
use serde::Serialize;

/// The typed report `-o yaml|json` emits (and the table renders).
#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    /// Repositories (namespaced + cluster-scoped), with readiness detail.
    pub repositories: Vec<RepoRow>,
    /// SnapshotPolicies with their last snapshot / verification.
    pub policies: Vec<PolicyRow>,
    /// SnapshotSchedules with firing detail.
    pub schedules: Vec<ScheduleRow>,
    /// SnapshotReplications with their last run's counters.
    pub snapshot_replications: Vec<SnapshotReplicationRow>,
    /// Maintenances with each track's latest run outcome. Empty when the
    /// cluster serves no `Maintenance` CRD.
    pub maintenances: Vec<MaintenanceRow>,
    /// Snapshots/Restores currently in a non-terminal phase.
    pub in_flight: InFlight,
    /// Objects reporting the kstatus `Stalled=True` condition.
    pub stalled: Vec<StalledRow>,
    /// Sections left out because they could not be read (e.g. a kind the
    /// caller may not list), one actionable line each. Absent when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// One repository line.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoRow {
    /// `Repository` or `ClusterRepository`.
    pub kind: String,
    /// Object name.
    pub name: String,
    /// Namespace; absent for ClusterRepository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// `status.phase` as reported.
    pub phase: String,
    /// Backend discriminant (`S3`, `Filesystem`, …).
    pub backend: String,
    /// `spec.mode` (ReadWrite/ReadOnly).
    pub mode: String,
    /// `spec.suspend`.
    pub suspended: bool,
    /// Whether a Maintenance covers it (`MaintenanceConfigured` condition), or
    /// `ManagedByServer` behind a kopia server.
    pub maintenance: String,
    /// `spec.identityDefaults.cluster` — this cluster's identity suffix when
    /// the repository is shared across clusters; absent when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    /// `status.catalog.foreignSnapshotCount` — snapshots the last catalog scan
    /// classified as another cluster's; absent when never scanned or the
    /// repository has no `cluster` identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreign_snapshots: Option<i64>,
    /// `status.catalog.discoveredBackupCount` — how many `Snapshot` CRs the
    /// last catalog scan materialized from history already in the repository;
    /// absent when the repository has never been scanned. Plain inventory: a
    /// non-zero count is normal for a shared or re-seeded repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovered: Option<i64>,
    /// `status.catalog.coverage` — how much of the repository the last catalog
    /// scan could see (`Complete`/`Capped`/`Partial`); absent when never
    /// scanned or reported by an operator that predates #476.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<CatalogCoverage>,
    /// The `Ready` condition message when the repo is NOT Ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// One policy line.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyRow {
    /// Object name.
    pub name: String,
    /// Namespace.
    pub namespace: String,
    /// The referenced repository (`kind/name`).
    pub repository: String,
    /// `spec.suspend`.
    pub suspended: bool,
    /// `status.lastSuccessfulSnapshot` (RFC3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_snapshot: Option<String>,
    /// `status.lastVerified` (RFC3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
    /// The `LastRunSucceeded` condition: `true`/`false` for the latest
    /// completed run of every cell, absent before any run completed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_succeeded: Option<bool>,
    /// The `LastRunSucceeded` message while the latest run failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_problem: Option<String>,
    /// `status.trigger.manual` — the manual-trigger token the recorded run
    /// belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_token: Option<String>,
    /// `status.trigger.phase` (`Pending`/`Running`/`Succeeded`/`Failed`) of
    /// that run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_phase: Option<String>,
    /// Whether `spec.trigger.manual` still carries `triggerToken`: `false`
    /// when the token was removed (the run is history) or changed (not yet
    /// observed). Absent when no run is recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_in_force: Option<bool>,
}

/// One schedule line.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRow {
    /// Object name.
    pub name: String,
    /// Namespace.
    pub namespace: String,
    /// `policyRef.name` or `selector` for policySelector fan-out.
    pub policy: String,
    /// The cron expression.
    pub cron: String,
    /// `spec.schedule.suspend`.
    pub suspended: bool,
    /// `status.lastSchedule.at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fire: Option<String>,
    /// `status.nextSchedule.at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_fire: Option<String>,
    /// `status.consecutiveFailures` when non-zero: back-to-back failed
    /// firings since the last successful one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consecutive_failures: Option<i64>,
    /// The `LastRunSucceeded` condition: `true`/`false` for the newest
    /// completed firing, absent before any firing completed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_succeeded: Option<bool>,
    /// The `LastRunSucceeded` message while the newest firing failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_problem: Option<String>,
}

/// One maintenance line: each track's latest outcome and the roll-up.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceRow {
    /// Object name.
    pub name: String,
    /// Namespace.
    pub namespace: String,
    /// The governed repository (`kind/name`, namespace-qualified).
    pub repository: String,
    /// `status.quick.lastOutcome` (`Succeeded`/`Failed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quick_last_outcome: Option<String>,
    /// `status.quick.consecutiveFailures` when non-zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quick_consecutive_failures: Option<i64>,
    /// `status.full.lastOutcome` (`Succeeded`/`Failed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_last_outcome: Option<String>,
    /// `status.full.consecutiveFailures` when non-zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_consecutive_failures: Option<i64>,
    /// The `LastRunSucceeded` condition over both tracks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_succeeded: Option<bool>,
    /// The `LastRunSucceeded` message while the latest run failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_problem: Option<String>,
}

/// One snapshot-replication line — the named consumer of
/// `SnapshotReplication.status.lastRun` (the wiring ratchet's contract for
/// those counters).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotReplicationRow {
    /// Object name.
    pub name: String,
    /// Namespace.
    pub namespace: String,
    /// The source repository (`kind/name`).
    pub source: String,
    /// The destination repository (`kind/name`).
    pub destination: String,
    /// `status.phase` as reported.
    pub phase: String,
    /// `spec.suspend`.
    pub suspended: bool,
    /// `status.lastReplicated` (RFC3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_replicated: Option<String>,
    /// `status.lastRun` counters (identitiesSelected / snapshotsCopied /
    /// alreadyPresent / failed / pruned).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<SnapshotReplicationRunStats>,
    /// The `Ready` condition message when the replication is NOT Ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Counts of non-terminal work.
#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InFlight {
    /// Snapshots in Pending/Running.
    pub snapshots: usize,
    /// Restores in Pending/Resolving/Restoring.
    pub restores: usize,
}

/// One stalled object (kstatus `Stalled=True`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StalledRow {
    /// Kind of the stalled object.
    pub kind: String,
    /// `namespace/name`.
    pub object: String,
    /// The Stalled condition's message.
    pub message: String,
    /// RFC3339 instant the Stalled condition last changed: when it stalled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}
