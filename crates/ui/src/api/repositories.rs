//! The repository endpoints: the fleet list and per-repository detail, covering
//! both `Repository` and `ClusterRepository`.
//!
//! # One row shape for two kinds
//!
//! `Repository` and `ClusterRepository` have separate CRDs — one namespaced, one
//! not — but the same story to tell, so both project onto
//! [`RepositorySummary`]. The kind survives as a field rather than as two
//! endpoints, because a fleet view that made the user look in two places for
//! "my repositories" would be answering the CRD's question instead of theirs.
//!
//! [`RepositorySummary`]: kopiur_ui_model::views::RepositorySummary

use axum::{Router, routing::get};

use crate::AppState;

mod handlers;
mod related;
mod view;

use handlers::{detail, list};
pub use view::{view_any_repository, view_cluster_repository, view_detail, view_repository};

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/repositories", get(list))
        .route("/repositories/{kind}/{name}", get(detail))
}

#[cfg(test)]
mod tests;
