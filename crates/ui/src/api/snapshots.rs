//! The `Snapshot` endpoints: the filtered, paginated list and per-snapshot
//! detail (stats, lineage, retention preview, gates, log tail).
//!
//! # The list is capped, never truncated
//!
//! A cluster can hold tens of thousands of `Snapshot` CRs. Assembling all of
//! them into one JSON body would take the server and the browser down together,
//! and quietly returning the first N would be worse: a backup table that silently
//! dropped rows reads as "these are all my backups". So a filter that selects
//! more than `KOPIUR_UI_SNAPSHOT_LIST_CAP` rows is a 422 naming the filters that
//! would narrow it.
//!
//! # Redaction is at the edge, not in the middle
//!
//! `status.logTail` and `status.failure.message` are kopia's own output, which
//! can carry a presigned URL or a token echoed back in an error. Both go through
//! [`crate::auth::redact::redact_text`] on the way out — the last thing that
//! happens before they become JSON.

use axum::{Router, routing::get};

use crate::AppState;

mod handlers;
mod plan;
mod preview;
mod query;
mod view;

pub use handlers::sorted_page;
use handlers::{detail, list, retention};
pub use plan::{plan_candidate_count, view_retention_plan};
pub use preview::{bucket_rules, policy_population, selected_by_policy, view_retention_preview};
pub use query::{
    ParsedFilter, PhaseFilter, RepoEntry, SnapshotQuery, filter_rows, list_values, name_filter,
    parse_phase, parse_repo_entry,
};
pub use view::{browsability, failure_view, view_detail, view_lineage, view_row};

/// How many rows a page holds when the caller does not say.
const DEFAULT_LIMIT: usize = 50;
/// The largest page a caller may ask for, however large a `limit` they send.
const MAX_LIMIT: usize = 500;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/snapshots", get(list))
        .route("/snapshots/{namespace}/{name}", get(detail))
        .route("/snapshots/{namespace}/{name}/retention", get(retention))
}

#[cfg(test)]
mod tests;
