//! Read models: flattened, browser-shaped projections of the CRD status
//! surface, one type per screen or table row.
//!
//! ## Why phases are *views*
//!
//! Each `*PhaseView` mirrors a CR's `status.phase` but adds an
//! `Unknown { raw }` variant. The UI is versioned independently of the operator
//! it talks to, so a newer controller writing a phase this build has never
//! heard of must degrade to a labelled chip carrying the raw string — never to
//! a deserialization error that blanks the whole table.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

mod actions;
mod browse;
mod diagnostics;
mod maintenance;
mod overview;
mod phases;
mod policy;
mod refs;
mod replication;
mod repository;
mod restore;
mod retention;
mod run_outcome;
mod snapshot;

pub use actions::ActionReceipt;
pub use browse::{DirEntryView, DirListing, EntryKind, SessionInfo};
pub use diagnostics::{
    DoctorCheckView, DoctorDenialView, DoctorObjectView, DoctorOtherObjectView, DoctorOutcomeView,
    DoctorReportView, DoctorScopeView, EventRow, GateDescriptor,
};
pub use maintenance::{MaintenanceRow, ManualRunView, RunStatusView};
pub use overview::{
    HealthCount, KindTally, NamespaceSummary, ObjectKind, OverviewView, StatusOverview,
};
pub use phases::{
    OriginView, ReplicationPhaseView, RepositoryPhaseView, RestorePhaseView, SnapshotPhaseView,
};
pub use policy::{PolicyDetail, PolicyRow, RepoVerificationView, RetentionView, ScheduleRow};
pub use refs::{
    ConditionView, FailureView, PolicyRef, ReplicationKind, ReplicationRef, SnapshotRefView,
};
pub use replication::{ReplicationsView, RepositoryReplicationRow, SnapshotReplicationRow};
pub use repository::{
    AdmittedNamespacesView, CatalogCoverageView, CatalogView, HealthProbeView,
    RepositoryAccessView, RepositoryDetail, RepositorySummary, SeedView, ServerView,
};
pub use restore::{
    RestoreClaimView, RestoreDetail, RestoreRetryView, RestoreRow, RestoreSourceView,
    RestoreTargetView,
};
pub use retention::{RetentionBucket, RetentionCandidate, RetentionPlan, RetentionPreview};
pub use run_outcome::{ReadinessModeView, RunVerdictView, TriggerPhaseView, TriggerView};
pub use snapshot::{Lineage, SnapshotDetail, SnapshotRow, SnapshotStatsView};

/// One page of a listing, carrying the window that produced it so the SPA can
/// render "showing 21-40 of 137" without a second request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Page<T> {
    /// The rows in this page.
    pub items: Vec<T>,
    /// How many rows exist across all pages.
    pub total: usize,
    /// Index of the first row in `items` within the full result set.
    pub offset: usize,
    /// Maximum rows the server was asked to return.
    pub limit: usize,
}
