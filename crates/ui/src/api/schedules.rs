//! `GET /api/v1/schedules` — `SnapshotSchedule` rows with their next and last
//! fire times.
//!
//! A schedule fires a policy either by naming it (`policyRef`) or by selecting
//! it (`policySelector`). Both are shown, and [`fires_policy`] is the one place
//! the two are reconciled. A selector is evaluated with the operator's own
//! matcher, so the answer is exact — but it stays *display only*: the UI never
//! re-derives an authorization, a fire time, or which run to create from it.

use axum::extract::State;
use axum::{Json, Router, routing::get};

use kopiur_api::common::effective_readiness;
use kopiur_api::expand::{label_selector_string, labels_match_selector};
use kopiur_api::gates::GateScope;
use kopiur_api::{SnapshotPolicy, SnapshotSchedule};
use kopiur_ui_model::views::ScheduleRow;

use crate::AppState;
use crate::api::problem::ApiError;
use crate::api::run_outcome::{last_run_failure, last_run_succeeded, readiness_mode_view};
use crate::api::{NamespaceQuery, UiQuery, client_for, failing_since, gate_hits};
use crate::auth::CurrentIdentity;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/schedules", get(list))
}

/// **Pure.** One schedule as a table row.
pub fn schedule_row(s: &SnapshotSchedule) -> ScheduleRow {
    let status = s.status.as_ref();
    let conditions = status
        .map(|st| st.conditions.as_slice())
        .unwrap_or_default();
    ScheduleRow {
        namespace: s.metadata.namespace.clone().unwrap_or_default(),
        name: s.metadata.name.clone().unwrap_or_default(),
        policy: s.spec.policy_ref.as_ref().map(|p| p.name.clone()),
        policy_selector: s.spec.policy_selector.as_ref().map(label_selector_string),
        // The cron is shown exactly as written, `H` token and all: the resolved
        // slot is deterministic but per-schedule, and rewriting it here would
        // show the user something they cannot find in their own manifest.
        cron: s.spec.schedule.cron.clone(),
        timezone: s.spec.schedule.timezone.clone(),
        suspended: s.spec.schedule.suspend,
        last_fire: status
            .and_then(|st| st.last_schedule.as_ref())
            .and_then(|r| r.at.clone()),
        next_fire: status
            .and_then(|st| st.next_schedule.as_ref())
            .and_then(|r| r.at.clone()),
        last_snapshot: status
            .and_then(|st| st.last_schedule.as_ref())
            .and_then(|r| r.snapshot_ref.as_ref())
            .map(|s| s.name.clone()),
        consecutive_failures: status.and_then(|st| st.consecutive_failures).unwrap_or(0),
        readiness_mode: readiness_mode_view(effective_readiness(s.spec.readiness.as_ref()).mode),
        last_run_succeeded: last_run_succeeded(conditions),
        last_run_failure: last_run_failure(conditions),
        last_run_failed_at: kopiur_ops::run_outcome::last_run_failed_at(conditions)
            .map(|t| t.to_rfc3339()),
        failing_since: failing_since(conditions),
        gates: gate_hits(conditions, GateScope::covers_snapshot_schedule),
    }
}

/// **Pure.** Whether this schedule would fire `policy`.
///
/// A `policyRef` matches by name in the schedule's own namespace — the CRD gives
/// a schedule no way to fire a policy elsewhere. A `policySelector` is evaluated
/// with [`labels_match_selector`], the same matcher the schedule reconciler and
/// its watch mapper use, so this answer is **exact** rather than an
/// approximation: `matchExpressions` included.
///
/// It was not, once. A local `matchLabels`-only version reported that a
/// `matchExpressions`-only selector fired *every* policy in its namespace, which
/// is the opposite of what that selector means. Sharing the operator's own
/// matcher is what makes the wire type able to promise exactness.
pub fn fires_policy(schedule: &SnapshotSchedule, policy: &SnapshotPolicy) -> bool {
    if schedule.metadata.namespace != policy.metadata.namespace {
        return false;
    }
    if let Some(policy_ref) = &schedule.spec.policy_ref {
        return policy_ref.name == policy.metadata.name.clone().unwrap_or_default();
    }
    let Some(selector) = &schedule.spec.policy_selector else {
        return false;
    };
    labels_match_selector(
        &policy.metadata.labels.clone().unwrap_or_default(),
        selector,
    )
}

/// `GET /api/v1/schedules?namespace=`
async fn list(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<Vec<ScheduleRow>>, ApiError> {
    let client = client_for(&app, &id)?;
    let items = app
        .source
        .list::<SnapshotSchedule>(&id, &client, q.namespace.as_deref())
        .await?;
    let mut rows: Vec<ScheduleRow> = items.iter().map(|s| schedule_row(s)).collect();
    rows.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(Json(rows))
}

#[cfg(test)]
mod tests;
