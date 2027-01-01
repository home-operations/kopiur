//! The `SnapshotPolicy` endpoints: the policy list and per-policy detail.
//!
//! A policy is the *recipe*; a `Snapshot` is one invocation of it and a
//! `SnapshotSchedule` is what fires it. The detail screen therefore joins in
//! both directions — the schedules that would fire this recipe and the snapshots
//! it has produced — because neither is reachable from the policy object alone.

use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get};

use kopiur_api::common::{RepositoryRef, ResolvedIdentity, effective_policy_readiness, repo_key};
use kopiur_api::gates::GateScope;
use kopiur_api::snapshot_policy::{SourceShape, is_multi_repo, repository_refs, source_shape};
use kopiur_api::{Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_ops::snapshots::{LoginRepositories, absolute, newest_first, repositories_to_check};
use kopiur_ui_model::views::{
    PolicyDetail, PolicyRow, RepoVerificationView, RetentionView, SnapshotRow,
};

use crate::AppState;
use crate::api::graph::policy_health;
use crate::api::login_repositories;
use crate::api::problem::{ApiError, not_found};
use crate::api::repository_refs::{ListedRepositories, load_for_policies};
use crate::api::run_outcome::{
    last_run_failure, last_run_succeeded, readiness_mode_view, trigger_view,
};
use crate::api::schedules::{fires_policy, schedule_row};
use crate::api::snapshots::view_row;
use crate::api::{
    NamespaceQuery, UiPath, UiQuery, client_for, conditions_view, gate_hits, repo_ref_display,
};
use crate::auth::CurrentIdentity;
use kopiur_ops::snapshots::taken_under;

/// How many recent runs the detail screen shows.
const RECENT_SNAPSHOTS: usize = 10;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/policies", get(list))
        .route("/policies/{namespace}/{name}", get(detail))
}

/// **Pure.** One policy as a table row.
pub fn view_row_of(policy: &SnapshotPolicy, listed: &ListedRepositories) -> PolicyRow {
    let namespace = policy.metadata.namespace.clone().unwrap_or_default();
    let status = policy.status.as_ref();
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    PolicyRow {
        name: policy.metadata.name.clone().unwrap_or_default(),
        repositories: repository_refs(&policy.spec)
            .map(|r| repo_ref_display(r, Some(&namespace)))
            .collect(),
        missing_repositories: listed.missing_for(policy),
        not_visible_repositories: listed.not_visible_for(policy),
        health: policy_health(policy, listed),
        multi_repo: is_multi_repo(&policy.spec),
        suspended: policy.spec.suspend,
        last_successful_snapshot: status.and_then(|s| s.last_successful_snapshot.clone()),
        last_verified: status.and_then(|s| s.last_verified.clone()),
        active_snapshot_count: status
            .and_then(|s| s.retention.as_ref())
            .and_then(|r| r.active_snapshot_count),
        readiness_mode: readiness_mode_view(
            effective_policy_readiness(policy.spec.readiness.as_ref()).mode,
        ),
        last_run_succeeded: last_run_succeeded(conditions),
        last_run_failure: last_run_failure(conditions),
        last_run_failed_at: kopiur_ops::run_outcome::last_run_failed_at(conditions)
            .map(|t| t.to_rfc3339()),
        trigger: trigger_view(policy),
        namespace,
    }
}

/// **Pure.** `spec.retention` as the wire view.
///
/// The CRD's counts are `u32` and the wire's are `i32`: both are bounded well
/// below either type's limit by the schema, and the wire keeps the signed type
/// TypeScript actually receives.
fn retention_view(r: &kopiur_api::common::Retention) -> RetentionView {
    RetentionView {
        keep_latest: r.keep_latest.map(|v| v as i32),
        keep_hourly: r.keep_hourly.map(|v| v as i32),
        keep_daily: r.keep_daily.map(|v| v as i32),
        keep_weekly: r.keep_weekly.map(|v| v as i32),
        keep_monthly: r.keep_monthly.map(|v| v as i32),
        keep_annual: r.keep_annual.map(|v| v as i32),
    }
}

/// **Pure.** Per-repository verification state.
///
/// A multi-repository policy records one entry per member; a single-repository
/// one records the flat `status.lastVerified`, which is projected onto the one
/// repository it writes to so the screen has a single shape to render.
fn verification_view(policy: &SnapshotPolicy) -> Vec<RepoVerificationView> {
    let namespace = policy.metadata.namespace.clone().unwrap_or_default();
    let status = policy.status.as_ref();
    let per_repo = status
        .map(|s| s.verification.as_slice())
        .unwrap_or_default();
    if !per_repo.is_empty() {
        return per_repo
            .iter()
            .map(|v| RepoVerificationView {
                repository: repo_ref_display(&v.repository, Some(&namespace)),
                last_verified: v.last_verified.clone(),
            })
            .collect();
    }
    repository_refs(&policy.spec)
        .map(|r| RepoVerificationView {
            repository: repo_ref_display(r, Some(&namespace)),
            last_verified: status.and_then(|s| s.last_verified.clone()),
        })
        .collect()
}

/// **Pure.** The source paths this recipe covers.
///
/// The resolved sources are preferred — they are what the last run actually
/// backed up — with the spec as the fallback for a recipe that has not run.
fn sources_view(policy: &SnapshotPolicy) -> Vec<String> {
    let resolved: Vec<String> = policy
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .map(|r| {
            r.sources
                .iter()
                .filter_map(|s| s.source_path.clone().or_else(|| s.pvc.clone()))
                .collect()
        })
        .unwrap_or_default();
    if !resolved.is_empty() {
        return resolved;
    }
    policy.spec.sources.iter().map(describe_source).collect()
}

/// **Pure.** A declared source, before expansion, in the terms the user wrote it.
///
/// A `pvcSelector` is rendered as the selector rather than as the PVCs it
/// matches: enumerating them needs a `persistentvolumeclaims` LIST the read API
/// does not perform, and showing an empty list would read as "this backs up
/// nothing".
///
/// Exhaustive over [`SourceShape`], so a new source form cannot compile until it
/// is described here. `Source` is a struct of optional shapes, so a stored
/// object with none or several set is representable; it reads `(invalid source)`
/// rather than guessing which shape was meant.
fn describe_source(source: &kopiur_api::snapshot_policy::Source) -> String {
    match source_shape(source) {
        Ok(SourceShape::Pvc(pvc)) => format!("pvc/{}", pvc.name),
        Ok(SourceShape::PvcSelector(selector)) => {
            let labels = selector
                .label_selector
                .as_ref()
                .map(kopiur_api::expand::label_selector_string)
                .unwrap_or_default();
            format!("pvcSelector({labels})")
        }
        Ok(SourceShape::Nfs(nfs)) => format!("nfs://{}{}", nfs.server, nfs.path),
        // The kopia path a stream source records under (`/stream/<fileName>`),
        // so the row reads the same as the identity it produces.
        Ok(SourceShape::Stream(stream)) => format!("stream/{}", stream.file_name),
        Err(_) => "(invalid source)".to_string(),
    }
}

/// **Pure.** The snapshots the policy detail screen lists: its newest, of `snapshots`.
fn recent_snapshots<'a>(
    policy: &SnapshotPolicy,
    snapshots: &'a [Arc<Snapshot>],
) -> Vec<&'a Snapshot> {
    let name = policy.metadata.name.as_deref().unwrap_or_default();
    let mut recent: Vec<&Snapshot> = snapshots
        .iter()
        .map(|s| &**s)
        .filter(|s| taken_under(s, name))
        .collect();
    recent.sort_by(|a, b| newest_first(a, b));
    recent.truncate(RECENT_SNAPSHOTS);
    recent
}

/// **Pure.** The one repository a policy writes into and the identity it does so
/// under, when there is one of each. Several repositories can record it under several
/// names, so there is then no single recorded identity to show.
fn sole_repository_and_identity(
    policy: &SnapshotPolicy,
) -> Option<(&RepositoryRef, &ResolvedIdentity)> {
    let resolved = policy.status.as_ref()?.resolved.as_ref()?;
    let mut repositories = repository_refs(&policy.spec);
    match (repositories.next(), repositories.next()) {
        (Some(only), None) => Some((only, resolved.identity.as_ref()?)),
        (Some(_) | None, _) => None,
    }
}

/// **Pure.** Everything the policy detail screen shows.
pub fn view_detail(
    policy: &SnapshotPolicy,
    listed: &ListedRepositories,
    schedules: &[Arc<SnapshotSchedule>],
    snapshots: &[Arc<Snapshot>],
    logins: &LoginRepositories,
) -> PolicyDetail {
    let conditions = policy
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default();

    let identity = policy
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.identity.as_ref());
    let owner_ns = policy.metadata.namespace.as_deref().unwrap_or_default();
    let recorded_identity = sole_repository_and_identity(policy)
        .and_then(|(repository, id)| logins.recorded_name(repository, owner_ns, id));

    PolicyDetail {
        row: view_row_of(policy, listed),
        identity: identity.map(kopiur_api::identity::identity_string),
        recorded_identity,
        sources: sources_view(policy),
        retention: policy.spec.retention.as_ref().map(retention_view),
        verification: verification_view(policy),
        schedules: schedules
            .iter()
            .filter(|s| fires_policy(s, policy))
            .map(|s| schedule_row(s))
            .collect(),
        recent_snapshots: recent_snapshots(policy, snapshots)
            .into_iter()
            .map(|s| view_row(s, logins))
            .collect::<Vec<SnapshotRow>>(),
        gates: gate_hits(conditions, GateScope::covers_snapshot_policy),
        conditions: conditions_view(conditions),
    }
}

/// `GET /api/v1/policies?namespace=`
async fn list(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<Vec<PolicyRow>>, ApiError> {
    let client = client_for(&app, &id)?;
    let policies = app
        .source
        .list::<SnapshotPolicy>(&id, &client, q.namespace.as_deref())
        .await?;
    let namespace = q.namespace.as_deref();
    let listed = load_for_policies(&app.source, &id, &client, namespace, &policies).await?;
    let mut rows: Vec<PolicyRow> = policies.iter().map(|p| view_row_of(p, &listed)).collect();
    rows.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(Json(rows))
}

/// `GET /api/v1/policies/{namespace}/{name}`
async fn detail(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((namespace, name)): UiPath<(String, String)>,
) -> Result<Json<PolicyDetail>, ApiError> {
    let client = client_for(&app, &id)?;
    let policy = app
        .source
        .get::<SnapshotPolicy>(&id, &client, Some(&namespace), &name)
        .await?
        .ok_or_else(|| {
            not_found(
                "SnapshotPolicy",
                Some(&namespace),
                &name,
                "It was deleted or renamed.",
                "policies",
            )
        })?;
    let schedules = app
        .source
        .list::<SnapshotSchedule>(&id, &client, Some(&namespace))
        .await?;
    let snapshots = app
        .source
        .list::<Snapshot>(&id, &client, Some(&namespace))
        .await?;
    let listed = load_for_policies(
        &app.source,
        &id,
        &client,
        Some(&namespace),
        std::slice::from_ref(&policy),
    )
    .await?;
    let mut wanted = repositories_to_check(recent_snapshots(&policy, &snapshots));
    wanted.extend(sole_repository_and_identity(&policy).map(|(r, _)| absolute(r, &namespace)));
    let logins = login_repositories::load(&app.source, &id, &client, &wanted).await;
    Ok(Json(view_detail(
        &policy, &listed, &schedules, &snapshots, &logins,
    )))
}

/// Whether a policy's repository set contains `key`. Exposed for the repository
/// detail screen's own join.
pub fn writes_into(policy: &SnapshotPolicy, key: &str) -> bool {
    let owner_ns = policy.metadata.namespace.clone().unwrap_or_default();
    repository_refs(&policy.spec).any(|r| repo_key(r, &owner_ns) == key)
}

#[cfg(test)]
mod tests;
