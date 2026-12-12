//! `GET /api/v1/status` — the overview the landing page renders: fleet counts,
//! work in flight, and what is stalled.
//!
//! # The report is the CLI's, verbatim
//!
//! The body is [`kopiur_ops::status::build_report`] serialized straight through,
//! not a second projection of it. `kubectl kopiur status` and the dashboard must
//! never disagree about whether a cluster is healthy, and the only way to
//! guarantee that is for both to render the same value — so
//! [`kopiur_ui_model::views::StatusOverview::report`] is deliberately opaque on
//! the wire and the SPA narrows it at the point of use.

use axum::extract::State;
use axum::{Json, Router, routing::get};
use chrono::Utc;

use kopiur_api::{
    ClusterRepository, Maintenance, Repository, Restore, Snapshot, SnapshotPolicy,
    SnapshotReplication, SnapshotSchedule,
};
use kopiur_ops::status::{StatusInputs, build_report};
use kopiur_ui_model::views::StatusOverview;

use crate::AppState;
use crate::api::problem::ApiError;
use crate::api::{NamespaceQuery, UiQuery, client_for};
use crate::auth::CurrentIdentity;
use crate::auth::identity::Identity;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/status", get(handler))
}

/// Copy the shared objects out of the read source into the owned `Vec`s
/// [`StatusInputs`] takes.
///
/// The clone is the price of `kopiur_ops` being front-end agnostic: its inputs
/// predate the UI's `Arc`-shaped cache and taking `&[Arc<K>]` there would make
/// the CLI carry a reference-counting scheme it has no use for.
fn owned<K: Clone>(items: Vec<std::sync::Arc<K>>) -> Vec<K> {
    items.iter().map(|k| K::clone(k)).collect()
}

/// An optional kind's list: the items, or — when the caller may not list
/// `plural` (403) — `None` plus a [`kopiur_ops::status::forbidden_section_note`]
/// pushed onto `notes`. Any other error stays fatal.
fn forbidden_as_absent<K>(
    listed: Result<Vec<std::sync::Arc<K>>, kopiur_ops::OpsError>,
    plural: &str,
    notes: &mut Vec<String>,
) -> Result<Option<Vec<std::sync::Arc<K>>>, ApiError> {
    match listed {
        Ok(items) => Ok(Some(items)),
        Err(kopiur_ops::OpsError::Forbidden { .. }) => {
            notes.push(kopiur_ops::status::forbidden_section_note(plural));
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// Gather the eight kinds one status pass reads, under the caller's identity.
async fn load(
    app: &AppState,
    id: &Identity,
    namespace: Option<&str>,
) -> Result<StatusOverview, ApiError> {
    let client = client_for(app, id)?;

    let repositories = app
        .source
        .list::<Repository>(id, &client, namespace)
        .await?;
    let cluster_repositories = app
        .source
        .list::<ClusterRepository>(id, &client, None)
        .await?;
    let policies = app
        .source
        .list::<SnapshotPolicy>(id, &client, namespace)
        .await?;
    let schedules = app
        .source
        .list::<SnapshotSchedule>(id, &client, namespace)
        .await?;
    let snapshots = app.source.list::<Snapshot>(id, &client, namespace).await?;
    let restores = app.source.list::<Restore>(id, &client, namespace).await?;
    // `Some(..)` unconditionally: `Source::list` already answers an absent
    // `SnapshotReplication` CRD with an empty list (the impersonated arm maps
    // the type-level 404, the cache arm never sees one), so "the CRD is not
    // installed" and "there are none" have already been folded together by the
    // time the report is built. Threading `None` through would need a second,
    // out-of-band probe of the API surface to re-learn what the read source
    // deliberately smoothed over.
    //
    // A 403 on either optional kind is NOT fatal (#871): the caller still gets
    // the rest of the overview, with the section left out and a note saying
    // why — the same contract `kubectl kopiur status` keeps.
    let mut notes = Vec::new();
    let snapshot_replications = forbidden_as_absent(
        app.source
            .list::<SnapshotReplication>(id, &client, namespace)
            .await,
        "snapshotreplications",
        &mut notes,
    )?;
    let maintenances = forbidden_as_absent(
        app.source.list::<Maintenance>(id, &client, namespace).await,
        "maintenances",
        &mut notes,
    )?;

    let inputs = StatusInputs {
        repositories: owned(repositories),
        cluster_repositories: owned(cluster_repositories),
        policies: owned(policies),
        schedules: owned(schedules),
        snapshot_replications: snapshot_replications.map(owned),
        maintenances: maintenances.map(owned),
        snapshots: owned(snapshots),
        restores: owned(restores),
        notes,
    };

    let report = serde_json::to_value(build_report(&inputs, None)).map_err(|e| {
        crate::api::problem::problem(
            500,
            "report-unserializable",
            "kopiur-ui assembled the cluster status but could not turn it into JSON.",
            format!("Serializing the status report failed: {e}. This is a kopiur-ui bug."),
            "report it at https://github.com/home-operations/kopiur/issues",
        )
    })?;

    Ok(StatusOverview {
        report,
        now: Utc::now().to_rfc3339(),
    })
}

/// `GET /api/v1/status`
async fn handler(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<StatusOverview>, ApiError> {
    Ok(Json(load(&app, &id, q.namespace.as_deref()).await?))
}

#[cfg(test)]
mod tests;
