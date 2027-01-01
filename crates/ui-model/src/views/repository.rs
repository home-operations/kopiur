//! `Repository`/`ClusterRepository` read models: the table row, the detail
//! screen, and the status sub-objects it shows.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{
    ConditionView, MaintenanceRow, PolicyRef, ReplicationRef, RepositoryPhaseView, ScheduleRow,
    SessionInfo,
};
use crate::graph::{GateHit, Health};

/// One row of the repositories table — `Repository` and `ClusterRepository`
/// projected into a single shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepositorySummary {
    /// `Repository` or `ClusterRepository`.
    pub kind: String,
    /// The `{kind}` URL segment for this row — `repository` or
    /// `cluster-repository`.
    ///
    /// Here so the SPA links to `/repositories/{kindPath}/{name}` and
    /// `DELETE /repositories/{kindPath}/{name}/session` without a local
    /// CRD-kind-to-segment mapping table. [`Self::kind`] is the CRD kind for
    /// display; this is the routing token, and the two differ in case and
    /// punctuation. Both routes also *accept* [`Self::kind`] itself, so a client
    /// that ignores this field still works — it is the canonical spelling, not
    /// the only one.
    ///
    /// `RepositoryDetail` carries it as `summary.kindPath`: one field, so the
    /// segment a row links with and the segment a detail screen links with
    /// cannot drift.
    pub kind_path: String,
    /// `metadata.name`.
    pub name: String,
    /// `metadata.namespace`; absent for `ClusterRepository`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// `status.phase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RepositoryPhaseView>,
    /// Coarse health derived from phase and conditions.
    pub health: Health,
    /// Which `spec.backend` variant this repository uses (`s3`, `filesystem`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// `spec.mode` — `ReadWrite` or `ReadOnly`.
    ///
    /// The same text `kubectl kopiur status` prints in its `MODE` column and
    /// `/api/v1/status` ships in its report, so one API cannot mean two things
    /// by `mode`. How clients *reach* the repository is [`Self::access`].
    pub mode: String,
    /// How kopiur reaches this repository.
    ///
    /// Split from [`Self::mode`] because access path and access rights are
    /// independent: a read-only repository can be behind a server or direct, and
    /// a UI that conflated them could not say which.
    pub access: RepositoryAccessView,
    /// `spec.suspend`.
    pub suspended: bool,
    /// `status.stats.snapshotCount`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_count: Option<i64>,
    /// `status.stats.totalSizeBytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size_bytes: Option<i64>,
    /// `status.stats.indexBlobCount`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_blob_count: Option<i64>,
    /// RFC3339 timestamp of the last successful stats observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_observed_at: Option<String>,
    /// `status.server.endpoint`: the web UI kopiur hosts for this repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_endpoint: Option<String>,
    /// For `ClusterRepository`: which namespaces `spec.allowedNamespaces`
    /// admits. Absent for a namespaced `Repository`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admits: Option<AdmittedNamespacesView>,
    /// RFC3339 instant its `Stalled=True` or `Ready=False` condition last
    /// changed: when it went wrong, not when it last succeeded. Absent while
    /// neither holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_since: Option<String>,
}

/// How kopiur reaches a repository. One answer, because a repository behind
/// somebody else's kopia server cannot host a web UI of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RepositoryAccessView {
    /// Every mover opens the storage itself.
    Direct,
    /// As [`Self::Direct`], and kopiur also runs kopia's web UI for it
    /// (`spec.server`). Movers do not go through that UI.
    HostsWebUi,
    /// Every mover logs in to a kopia server that somebody else runs
    /// (`spec.backend.kopiaServer`). Only the server opens the storage, so its
    /// owner runs maintenance and kopiur cannot see the storage's size.
    KopiaServer {
        /// The server's address. Absent when the spec holds one kopia would not
        /// accept, which is not repeated because it may hold a password.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// The user movers log in as, as `username@hostname`. Absent when the spec
        /// holds a name kopia would not accept. The password, and which Secret
        /// holds it, are never sent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<String>,
    },
}

/// Which namespaces a `ClusterRepository` admits, read from its spec.
///
/// Named rather than counted: the controller's `status.allowedNamespaceCount`
/// writes `-1` for "all" and `0` for an unresolved selector, and neither is a
/// count a person can read. Exhaustive over `AllowedNamespaces`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum AdmittedNamespacesView {
    /// `allowedNamespaces: { all: true }`.
    All,
    /// `allowedNamespaces: { all: false }` — admits none.
    None,
    /// An explicit list of this many namespaces.
    Listed {
        /// How many namespaces the list names.
        count: u32,
    },
    /// Namespaces matching a label selector, rendered as `k=v,…`.
    Selector {
        /// The selector, in `kubectl -l` form.
        selector: String,
    },
}

/// Everything the repository detail screen shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepositoryDetail {
    /// The same fields the table row shows.
    pub summary: RepositorySummary,
    /// `status.resolved.identity.cluster` — the cluster identity component the
    /// operator resolved for snapshots written here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_cluster: Option<String>,
    /// Catalog-scan results, when catalog discovery is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CatalogView>,
    /// Health-probe results, when probing is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthProbeView>,
    /// The web UI kopiur hosts for this repository, once it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerView>,
    /// Seed/bootstrap state, when this repository was seeded from another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<SeedView>,
    /// The `Maintenance` resource governing this repository, managed or
    /// externally authored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<MaintenanceRow>,
    /// Gates currently holding this repository back.
    pub gates: Vec<GateHit>,
    /// `status.conditions`.
    pub conditions: Vec<ConditionView>,
    /// Policies that write into this repository.
    pub policies: Vec<PolicyRef>,
    /// Schedules that fire any policy writing into this repository, sorted by
    /// namespace then name — the "fired by" end of its relationships.
    pub schedules: Vec<ScheduleRow>,
    /// Replications that read from this repository.
    pub replications_out: Vec<ReplicationRef>,
    /// Replications that write into this repository.
    pub replications_in: Vec<ReplicationRef>,
    /// Browse sessions currently open against this repository.
    pub sessions: Vec<SessionInfo>,
}

/// `Repository.status.catalog` — what a catalog scan found in the repository.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CatalogView {
    /// Kopia snapshots discovered and adopted as `Snapshot` resources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_backup_count: Option<i64>,
    /// Kopia snapshots present in the repository that no kopiur identity claims.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign_snapshot_count: Option<i64>,
    /// RFC3339 timestamp of the last catalog scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh_at: Option<String>,
    /// How much of the repository that scan could see; absent when an operator
    /// that predates #476 wrote the status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<CatalogCoverageView>,
}

/// View of `status.catalog.coverage` (#476): whether `discoveredBackupCount`
/// is the whole repository or only the newest window of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum CatalogCoverageView {
    /// The listing held every snapshot.
    Complete,
    /// Only the newest window was materialized; rows whose snapshots were
    /// deleted repository-side still expire.
    Capped,
    /// Only the newest window was materialized AND membership was unknown, so
    /// rows whose snapshots were deleted repository-side are kept.
    Partial,
    /// A coverage this build does not recognize.
    Unknown {
        /// The value exactly as the operator wrote it.
        raw: String,
    },
}

/// `Repository.status.health` — the periodic connectivity probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HealthProbeView {
    /// RFC3339 timestamp of the most recent probe, successful or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_probe_at: Option<String>,
    /// RFC3339 timestamp of the most recent successful probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_healthy_at: Option<String>,
    /// Probe failures since the last success; drives the `Degraded` health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consecutive_probe_failures: Option<i64>,
}

/// `Repository.status.server` — the kopia web UI kopiur hosts, when enabled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ServerView {
    /// Address clients connect to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Whether the server admits writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// How the server authenticates clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
}

/// `Repository.status.seed` — how this repository was bootstrapped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SeedView {
    /// Which seeding strategy ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The repository that was seeded from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// RFC3339 timestamp of when seeding completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeded_at: Option<String>,
    /// How many snapshots the seed copied across.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots_copied: Option<i64>,
}
