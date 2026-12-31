//! `GET /api/v1/replications` — `RepositoryReplication` and `SnapshotReplication`
//! rows.
//!
//! The two kinds copy different things — one syncs a repository's blobs to a bare
//! backend, the other migrates selected snapshots between repository CRs — so
//! they have different rows and are returned side by side under one request
//! rather than forced into a shared shape that would fit neither.

use axum::extract::State;
use axum::{Json, Router, routing::get};

use kopiur_api::{RepositoryReplication, SnapshotReplication};
use kopiur_ui_model::views::{ReplicationsView, RepositoryReplicationRow, SnapshotReplicationRow};

use crate::AppState;
use crate::api::problem::ApiError;
use crate::api::{
    NamespaceQuery, UiQuery, client_for, failing_since, repo_ref_display,
    repository_replication_phase_view, snapshot_replication_phase_view,
};
use crate::auth::CurrentIdentity;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/replications", get(list))
}

/// **Pure.** One `RepositoryReplication` as a table row.
pub fn repository_replication_row(r: &RepositoryReplication) -> RepositoryReplicationRow {
    let namespace = r.metadata.namespace.clone().unwrap_or_default();
    let status = r.status.as_ref();
    RepositoryReplicationRow {
        name: r.metadata.name.clone().unwrap_or_default(),
        source: repo_ref_display(&r.spec.source_ref, Some(&namespace)),
        destination_backend: status
            .and_then(|s| s.destination_backend.clone())
            .or_else(|| Some(r.spec.destination.kind_str().to_string())),
        cron: r.spec.schedule.cron.clone(),
        suspended: r.spec.suspend,
        phase: status
            .and_then(|s| s.phase.as_ref())
            .map(repository_replication_phase_view),
        last_replicated: status.and_then(|s| s.last_replicated.clone()),
        next_scheduled_at: status.and_then(|s| s.next_scheduled_at.clone()),
        last_replicated_bytes: status.and_then(|s| s.last_replicated_bytes),
        last_replicated_blobs: status.and_then(|s| s.last_replicated_blobs),
        failing_since: failing_since(status.map(|s| s.conditions.as_slice()).unwrap_or_default()),
        namespace,
    }
}

/// **Pure.** One `SnapshotReplication` as a table row.
pub fn snapshot_replication_row(r: &SnapshotReplication) -> SnapshotReplicationRow {
    let namespace = r.metadata.namespace.clone().unwrap_or_default();
    let status = r.status.as_ref();
    let run = status.and_then(|s| s.last_run.as_ref());
    SnapshotReplicationRow {
        name: r.metadata.name.clone().unwrap_or_default(),
        source: repo_ref_display(&r.spec.source_ref, Some(&namespace)),
        destination: repo_ref_display(&r.spec.destination_ref, Some(&namespace)),
        cron: r.spec.schedule.cron.clone(),
        suspended: r.spec.suspend,
        phase: status
            .and_then(|s| s.phase.as_ref())
            .map(snapshot_replication_phase_view),
        last_replicated: status.and_then(|s| s.last_replicated.clone()),
        identities_selected: run.and_then(|s| s.identities_selected),
        snapshots_copied: run.and_then(|s| s.snapshots_copied),
        already_present: run.and_then(|s| s.already_present),
        failed: run.and_then(|s| s.failed),
        pruned: run.and_then(|s| s.pruned),
        stale_copies_removed: run.and_then(|s| s.stale_copies_removed),
        damaged_copies: run.and_then(|s| s.damaged_copies),
        failing_since: failing_since(status.map(|s| s.conditions.as_slice()).unwrap_or_default()),
        namespace,
    }
}

/// `GET /api/v1/replications?namespace=`
async fn list(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<ReplicationsView>, ApiError> {
    let namespace = q.namespace.as_deref();
    let client = client_for(&app, &id)?;

    let repository_items = app
        .source
        .list::<RepositoryReplication>(&id, &client, namespace)
        .await?;
    let snapshot_items = app
        .source
        .list::<SnapshotReplication>(&id, &client, namespace)
        .await?;

    let mut repository: Vec<RepositoryReplicationRow> = repository_items
        .iter()
        .map(|r| repository_replication_row(r))
        .collect();
    repository.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));

    let mut snapshot: Vec<SnapshotReplicationRow> = snapshot_items
        .iter()
        .map(|r| snapshot_replication_row(r))
        .collect();
    snapshot.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));

    Ok(Json(ReplicationsView {
        repository,
        snapshot,
    }))
}

#[cfg(test)]
mod tests;
