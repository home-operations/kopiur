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
    ClusterRepository, Maintenance, Repository, RepositoryReplication, Restore, RestorePhase,
    Snapshot, SnapshotPhase, SnapshotPolicy, SnapshotReplication, SnapshotSchedule,
};
use kopiur_ui_model::graph::Health;
use kopiur_ui_model::views::{HealthCount, KindTally, ObjectKind, OverviewView};

use crate::AppState;
use crate::api::graph::{
    has_error_gate, policy_health, repository_replication_health, snapshot_replication_health,
};
use crate::api::problem::ApiError;
use crate::api::repositories::{view_cluster_repository, view_repository};
use crate::api::repository_refs::{ListedRepositories, policy_references, referenced_namespaces};
use crate::api::restores::ended_at;
use crate::api::{NamespaceQuery, UiQuery, client_for, gate_hits};
use crate::auth::CurrentIdentity;
use kopiur_ops::{OpsError, OpsErrorKind};

/// Snapshots, and restores that have finished, are counted over this many
/// trailing hours.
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

/// **Pure.** A snapshot's state. `Discovered` is healthy: kopiur did not make
/// that backup, but it exists and can be restored, and the snapshot list sorts
/// and colours it the same way. Only a phase this build cannot read, or no
/// phase at all, is unknown.
pub fn snapshot_health(s: &Snapshot) -> Health {
    match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
        Some(SnapshotPhase::Succeeded | SnapshotPhase::Unchanged | SnapshotPhase::Discovered) => {
            Health::Healthy
        }
        Some(SnapshotPhase::Pending | SnapshotPhase::Running | SnapshotPhase::Deleting) => {
            Health::Pending
        }
        Some(SnapshotPhase::Failed) => Health::Failed,
        Some(SnapshotPhase::Unknown(_)) | None => Health::Unknown,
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

/// **Pure.** A schedule publishes no health: suspended, or failed while an
/// error-severity gate stops it firing or it has consecutive failed runs, else
/// healthy.
pub fn schedule_health(s: &SnapshotSchedule) -> Health {
    if s.spec.schedule.suspend {
        return Health::Suspended;
    }
    let Some(status) = s.status.as_ref() else {
        return Health::Healthy;
    };
    let gates = gate_hits(&status.conditions, GateScope::covers_snapshot_schedule);
    if has_error_gate(&gates) || status.consecutive_failures.is_some_and(|n| n > 0) {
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

/// How one object counts in its kind's tally.
#[derive(Debug, Clone, PartialEq)]
pub enum Counted {
    /// In this state.
    As(Health),
    /// Its state depends on something the caller may not see. Apart from
    /// [`Health::Unknown`], which says something about the object and is worth
    /// looking into; this says something about the caller.
    NotVisible,
}

impl From<Health> for Counted {
    fn from(health: Health) -> Self {
        Self::As(health)
    }
}

/// **Pure.** How a policy counts. It publishes no phase, so the only thing that
/// makes [`policy_health`] unknown is a repository the caller may not see.
fn count_policy(p: &SnapshotPolicy, listed: &ListedRepositories) -> Counted {
    match policy_health(p, listed) {
        Health::Unknown => Counted::NotVisible,
        known @ (Health::Healthy
        | Health::Degraded
        | Health::Failed
        | Health::Suspended
        | Health::Pending) => Counted::As(known),
    }
}

/// **Pure.** One kind's tally: the total and the non-zero states, worst first.
pub fn kind_tally<C: Into<Counted>>(
    kind: ObjectKind,
    objects: impl IntoIterator<Item = C>,
) -> KindTally {
    let objects: Vec<Counted> = objects.into_iter().map(Into::into).collect();
    let count = |wanted: &Counted| {
        let count = objects.iter().filter(|c| *c == wanted).count();
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    let by_health = WORST_FIRST
        .iter()
        .map(|h| HealthCount {
            health: h.clone(),
            count: count(&Counted::As(h.clone())),
        })
        .filter(|h| h.count > 0)
        .collect();
    KindTally {
        kind,
        total: u32::try_from(objects.len()).unwrap_or(u32::MAX),
        by_health,
        not_visible: count(&Counted::NotVisible),
        refused: false,
    }
}

/// **Pure.** One kind's tally from its list read. A kind the caller may not
/// list is a refused tally rather than a failed overview: someone who may read
/// repositories but not replications still sees every count they are allowed.
/// Any other failure still fails the whole response.
pub fn tally_or_refused<K, C: Into<Counted>>(
    kind: ObjectKind,
    listed: Result<Vec<Arc<K>>, OpsError>,
    count: impl Fn(&Arc<K>) -> C,
) -> Result<KindTally, ApiError> {
    match listed {
        Ok(objects) => Ok(kind_tally(kind, objects.iter().map(count))),
        Err(error) if error.kind() == OpsErrorKind::Forbidden => Ok(KindTally {
            kind,
            total: 0,
            by_health: Vec::new(),
            not_visible: 0,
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

/// **Pure.** The restores that are not finished, plus those that finished within
/// the last `hours`. A Restore stays in the cluster until someone deletes it, so
/// without the window one that failed weeks ago would keep the overview red.
/// One that is still running, or whose phase this build cannot read, is always
/// current.
pub fn current_restores(
    restores: &[Arc<Restore>],
    now: DateTime<Utc>,
    hours: i64,
) -> impl Iterator<Item = &Arc<Restore>> {
    let since = now - Duration::hours(hours);
    restores.iter().filter(move |r| match ended_or_created(r) {
        Some(at) => at >= since,
        None => true,
    })
}

/// When a finished restore ended, else when it was created. `None` for one that
/// has not finished, and for one nothing dates.
fn ended_or_created(r: &Restore) -> Option<DateTime<Utc>> {
    let phase = r.status.as_ref().and_then(|s| s.phase.as_ref())?;
    if !phase.is_terminal() {
        return None;
    }
    ended_at(r).or_else(|| {
        r.metadata
            .creation_timestamp
            .as_ref()
            .and_then(kopiur_ops::snapshots::meta_time)
    })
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

    let repositories = src.list::<Repository>(&id, &client, ns).await;
    let cluster_repositories = src.list::<ClusterRepository>(&id, &client, ns).await;
    let policies = src.list::<SnapshotPolicy>(&id, &client, ns).await;
    let listed = ListedRepositories::covering(
        src,
        &id,
        &client,
        ns,
        repositories.as_deref().ok(),
        cluster_repositories.as_deref().ok(),
        &referenced_namespaces(policy_references(policies.as_deref().unwrap_or_default())),
    )
    .await?;

    let kinds = vec![
        tally_or_refused(ObjectKind::Repository, repositories, |r| {
            view_repository(r).health
        })?,
        tally_or_refused(ObjectKind::ClusterRepository, cluster_repositories, |r| {
            view_cluster_repository(r).health
        })?,
        tally_or_refused(
            ObjectKind::Maintenance,
            src.list::<Maintenance>(&id, &client, ns).await,
            |m| maintenance_health(m),
        )?,
        tally_or_refused(ObjectKind::SnapshotPolicy, policies, |p| {
            count_policy(p, &listed)
        })?,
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
            src.list::<Restore>(&id, &client, ns).await.map(|all| {
                current_restores(&all, now, i64::from(SNAPSHOT_WINDOW_HOURS))
                    .cloned()
                    .collect()
            }),
            |r| restore_health(r),
        )?,
        tally_or_refused(
            ObjectKind::RepositoryReplication,
            src.list::<RepositoryReplication>(&id, &client, ns).await,
            |r| repository_replication_health(r),
        )?,
        tally_or_refused(
            ObjectKind::SnapshotReplication,
            src.list::<SnapshotReplication>(&id, &client, ns).await,
            |r| snapshot_replication_health(r),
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
