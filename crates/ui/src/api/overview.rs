//! `GET /api/v1/overview` — how many objects of each kind are in scope, and
//! how many of them are in each health state.
//!
//! The overview's "fleet by kind" tiles. Every kind is listed through
//! [`Source::list`](crate::cache::Source::list), so the counts are exactly what
//! the caller may see, and a kind the caller may not list is reported as
//! refused rather than failing the rest. Only repositories publish a health of their own; every
//! other kind is bucketed here from its phase or its facts, by exhaustive
//! matches, so an unrecognised phase is `Unknown` and never healthy.

use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get};
use chrono::{DateTime, Duration, Utc};

use kopiur_api::gates::GateScope;
use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryReplication, RepositoryReplicationPhase,
    Restore, RestorePhase, Snapshot, SnapshotPhase, SnapshotPolicy, SnapshotReplication,
    SnapshotReplicationPhase, SnapshotSchedule,
};
use kopiur_ui_model::graph::{GateSeverityView, Health};
use kopiur_ui_model::views::{HealthCount, KindTally, ObjectKind, OverviewView};

use crate::AppState;
use crate::api::problem::ApiError;
use crate::api::repositories::{view_cluster_repository, view_repository};
use crate::api::{NamespaceQuery, UiQuery, client_for, gate_hits};
use crate::auth::CurrentIdentity;
use kopiur_ops::{OpsError, OpsErrorKind};

/// Snapshots are counted over this many trailing hours.
pub const SNAPSHOT_WINDOW_HOURS: u32 = 24;

/// The order a tally lists its states in: worst first.
const WORST_FIRST: [Health; 6] = [
    Health::Failed,
    Health::Degraded,
    Health::Pending,
    Health::Unknown,
    Health::Suspended,
    Health::Healthy,
];

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/overview", get(handler))
}

/// **Pure.** A snapshot's state. `Discovered` is a backup kopiur did not make,
/// so it is not ours to call healthy.
pub fn snapshot_health(s: &Snapshot) -> Health {
    match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
        Some(SnapshotPhase::Succeeded | SnapshotPhase::Unchanged) => Health::Healthy,
        Some(SnapshotPhase::Pending | SnapshotPhase::Running | SnapshotPhase::Deleting) => {
            Health::Pending
        }
        Some(SnapshotPhase::Failed) => Health::Failed,
        Some(SnapshotPhase::Discovered | SnapshotPhase::Unknown(_)) | None => Health::Unknown,
    }
}

/// **Pure.** A restore's state.
pub fn restore_health(r: &Restore) -> Health {
    match r.status.as_ref().and_then(|st| st.phase.as_ref()) {
        Some(RestorePhase::Completed) => Health::Healthy,
        Some(RestorePhase::Pending | RestorePhase::Resolving | RestorePhase::Restoring) => {
            Health::Pending
        }
        Some(RestorePhase::Failed) => Health::Failed,
        Some(RestorePhase::Unknown(_)) | None => Health::Unknown,
    }
}

/// **Pure.** A `RepositoryReplication`'s state.
pub fn repository_replication_health(phase: Option<&RepositoryReplicationPhase>) -> Health {
    match phase {
        Some(RepositoryReplicationPhase::Succeeded) => Health::Healthy,
        Some(RepositoryReplicationPhase::Pending | RepositoryReplicationPhase::Replicating) => {
            Health::Pending
        }
        Some(RepositoryReplicationPhase::Failed) => Health::Failed,
        Some(RepositoryReplicationPhase::Suspended) => Health::Suspended,
        Some(RepositoryReplicationPhase::Unknown(_)) | None => Health::Unknown,
    }
}

/// **Pure.** A `SnapshotReplication`'s state.
pub fn snapshot_replication_health(phase: Option<&SnapshotReplicationPhase>) -> Health {
    match phase {
        Some(SnapshotReplicationPhase::Succeeded) => Health::Healthy,
        Some(SnapshotReplicationPhase::Pending | SnapshotReplicationPhase::Replicating) => {
            Health::Pending
        }
        Some(SnapshotReplicationPhase::Failed) => Health::Failed,
        Some(SnapshotReplicationPhase::Suspended) => Health::Suspended,
        Some(SnapshotReplicationPhase::Unknown(_)) | None => Health::Unknown,
    }
}

/// **Pure.** A policy publishes no health: suspended, or failed when an
/// error-severity gate holds it, else healthy — the graph's policy rule.
pub fn policy_health(p: &SnapshotPolicy) -> Health {
    if p.spec.suspend {
        return Health::Suspended;
    }
    let conditions = p
        .status
        .as_ref()
        .map_or(&[][..], |s| s.conditions.as_slice());
    if gate_hits(conditions, GateScope::covers_snapshot_policy)
        .iter()
        .any(|g| g.severity == GateSeverityView::Error)
    {
        Health::Failed
    } else {
        Health::Healthy
    }
}

/// **Pure.** A schedule publishes no health: suspended, or failed while it has
/// consecutive failed runs, else healthy.
pub fn schedule_health(s: &SnapshotSchedule) -> Health {
    if s.spec.schedule.suspend {
        Health::Suspended
    } else if s
        .status
        .as_ref()
        .and_then(|st| st.consecutive_failures)
        .is_some_and(|n| n > 0)
    {
        Health::Failed
    } else {
        Health::Healthy
    }
}

/// **Pure.** Maintenance publishes no health: failed while either track has
/// consecutive failed runs, else healthy. A track that has never run is a loud
/// fact on its card, not a failure here — a new repository has not yet had
/// its first full run, and that is not something to fix.
pub fn maintenance_health(m: &Maintenance) -> Health {
    let failing = m.status.as_ref().is_some_and(|st| {
        [st.quick.as_ref(), st.full.as_ref()]
            .into_iter()
            .flatten()
            .any(|run| run.consecutive_failures.is_some_and(|n| n > 0))
    });
    if failing {
        Health::Failed
    } else {
        Health::Healthy
    }
}

/// **Pure.** One kind's tally: the total and the non-zero states, worst first.
pub fn kind_tally(kind: ObjectKind, states: impl IntoIterator<Item = Health>) -> KindTally {
    let states: Vec<Health> = states.into_iter().collect();
    let by_health = WORST_FIRST
        .iter()
        .filter_map(|h| {
            let count = states.iter().filter(|s| *s == h).count();
            (count > 0).then(|| HealthCount {
                health: h.clone(),
                count: u32::try_from(count).unwrap_or(u32::MAX),
            })
        })
        .collect();
    KindTally {
        kind,
        total: u32::try_from(states.len()).unwrap_or(u32::MAX),
        by_health,
        refused: false,
    }
}

/// **Pure.** One kind's tally from its list read. A kind the caller may not
/// list is a refused tally rather than a failed overview: someone who may read
/// repositories but not replications still sees every count they are allowed.
/// Any other failure still fails the whole response.
pub fn tally_or_refused<K>(
    kind: ObjectKind,
    listed: Result<Vec<Arc<K>>, OpsError>,
    health: impl Fn(&Arc<K>) -> Health,
) -> Result<KindTally, ApiError> {
    match listed {
        Ok(objects) => Ok(kind_tally(kind, objects.iter().map(health))),
        Err(error) if error.kind() == OpsErrorKind::Forbidden => Ok(KindTally {
            kind,
            total: 0,
            by_health: Vec::new(),
            refused: true,
        }),
        Err(error) => Err(error.into()),
    }
}

/// **Pure.** The snapshots whose run started (or, unstarted, were created)
/// within the last `hours` — the ops sort key, so "recent" means what the
/// snapshot list's newest-first order means.
pub fn within_window(
    snapshots: &[Arc<Snapshot>],
    now: DateTime<Utc>,
    hours: i64,
) -> impl Iterator<Item = &Arc<Snapshot>> {
    let since = now - Duration::hours(hours);
    snapshots
        .iter()
        .filter(move |s| kopiur_ops::snapshots::sort_key(s) >= since)
}

/// `GET /api/v1/overview?namespace=`
async fn handler(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<OverviewView>, ApiError> {
    let client = client_for(&app, &id)?;
    let ns = q.namespace.as_deref();
    let src = &app.source;
    let now = Utc::now();

    let kinds = vec![
        tally_or_refused(
            ObjectKind::Repository,
            src.list::<Repository>(&id, &client, ns).await,
            |r| view_repository(r).health,
        )?,
        tally_or_refused(
            ObjectKind::ClusterRepository,
            src.list::<ClusterRepository>(&id, &client, ns).await,
            |r| view_cluster_repository(r).health,
        )?,
        tally_or_refused(
            ObjectKind::Maintenance,
            src.list::<Maintenance>(&id, &client, ns).await,
            |m| maintenance_health(m),
        )?,
        tally_or_refused(
            ObjectKind::SnapshotPolicy,
            src.list::<SnapshotPolicy>(&id, &client, ns).await,
            |p| policy_health(p),
        )?,
        tally_or_refused(
            ObjectKind::SnapshotSchedule,
            src.list::<SnapshotSchedule>(&id, &client, ns).await,
            |s| schedule_health(s),
        )?,
        tally_or_refused(
            ObjectKind::Snapshot,
            src.list::<Snapshot>(&id, &client, ns).await.map(|all| {
                within_window(&all, now, i64::from(SNAPSHOT_WINDOW_HOURS))
                    .cloned()
                    .collect()
            }),
            |s| snapshot_health(s),
        )?,
        tally_or_refused(
            ObjectKind::Restore,
            src.list::<Restore>(&id, &client, ns).await,
            |r| restore_health(r),
        )?,
        tally_or_refused(
            ObjectKind::RepositoryReplication,
            src.list::<RepositoryReplication>(&id, &client, ns).await,
            |r| repository_replication_health(r.status.as_ref().and_then(|st| st.phase.as_ref())),
        )?,
        tally_or_refused(
            ObjectKind::SnapshotReplication,
            src.list::<SnapshotReplication>(&id, &client, ns).await,
            |r| snapshot_replication_health(r.status.as_ref().and_then(|st| st.phase.as_ref())),
        )?,
    ];

    Ok(Json(OverviewView {
        kinds,
        snapshot_window_hours: SNAPSHOT_WINDOW_HOURS,
        generated_at: now.to_rfc3339(),
    }))
}

#[cfg(test)]
mod tests;
