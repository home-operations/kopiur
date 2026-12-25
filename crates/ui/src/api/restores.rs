//! The `Restore` endpoints: the restore list and per-restore detail.
//!
//! The list answers [`RestoreRow`]; the detail answers [`RestoreDetail`], which
//! wraps that row and adds what a table has no room for — the conditions, the
//! source as it was *resolved and pinned* (which is what the run will read,
//! whatever the spec now says), the PVC actually being written to, the failure
//! block, and the redacted log tail.
//!
//! # Redaction is at the edge, as it is for snapshots
//!
//! `status.logTail` and `status.failure.message` are kopia's own output and can
//! carry a presigned URL or a token echoed back in an error, so both go through
//! [`crate::auth::redact::redact_text`] on the way out. `failure_view` is the
//! *snapshot* module's, reused rather than re-written: two failure renderings
//! would be two places to forget the redaction.

use axum::extract::State;
use axum::{Json, Router, routing::get};

use chrono::{DateTime, Utc};

use kopiur_api::consts::READY_CONDITION;
use kopiur_api::restore::ResolutionOutcome;
use kopiur_api::{Restore, RestorePhase};
use kopiur_ops::conditions::{failing_since, transition_time};
use kopiur_ui_model::views::{
    RestoreClaimView, RestoreDetail, RestoreRetryView, RestoreRow, RestoreSourceView,
    RestoreTargetView, SnapshotRefView,
};

use crate::AppState;
use crate::api::problem::{ApiError, not_found};
use crate::api::snapshots::failure_view;
use crate::api::{
    NamespaceQuery, UiPath, UiQuery, client_for, conditions_view, repo_ref_display,
    restore_claim_phase_label, restore_phase_view,
};
use crate::auth::CurrentIdentity;
use crate::auth::redact::redact_text;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/restores", get(list))
        .route("/restores/{namespace}/{name}", get(detail))
}

/// **Pure.** One restore as a table row.
pub fn restore_row(r: &Restore) -> RestoreRow {
    let namespace = r.metadata.namespace.clone().unwrap_or_default();
    let status = r.status.as_ref();
    let resolved = status.and_then(|s| s.resolved.as_ref());
    let timing = status.and_then(|s| s.timing.as_ref());
    let progress = status.and_then(|s| s.progress.as_ref());

    RestoreRow {
        name: r.metadata.name.clone().unwrap_or_default(),
        phase: status
            .and_then(|s| s.phase.as_ref())
            .map(restore_phase_view),
        // The pinned discriminant is preferred over the spec's: it is what the
        // run actually resolved, and it survives a spec edit.
        source_kind: status
            .and_then(|s| s.source_kind.clone())
            .or_else(|| Some(r.spec.source.kind_str().to_string())),
        target_kind: r.spec.target.kind_str().to_string(),
        repository: resolved
            .and_then(|res| res.repository.as_ref())
            .or(r.spec.repository.as_ref())
            .map(|rr| repo_ref_display(rr, Some(&namespace))),
        kopia_snapshot_id: resolved.and_then(|res| res.kopia_snapshot_id.clone()),
        start_time: timing.and_then(|t| t.start_time.clone()),
        end_time: timing.and_then(|t| t.end_time.clone()),
        bytes_restored: progress.and_then(|p| p.bytes_restored),
        files_restored: progress.and_then(|p| p.files_restored),
        claims: claims_view(r),
        namespace,
    }
}

/// **Pure.** When a finished restore ended. `None` while it is not finished.
///
/// `status.timing.endTime` when the run recorded one. Older operators did not,
/// so then it is when the terminal verdict was written: `Ready` turning `True`
/// on a completed restore, or the failure marker of a failed one.
pub fn ended_at(r: &Restore) -> Option<DateTime<Utc>> {
    let status = r.status.as_ref()?;
    let recorded = status
        .timing
        .as_ref()
        .and_then(|t| t.end_time.as_deref())
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&Utc));
    match status.phase.as_ref()? {
        RestorePhase::Completed => recorded.or_else(|| {
            status
                .conditions
                .iter()
                .find(|c| c.type_ == READY_CONDITION && c.status == "True")
                .and_then(transition_time)
        }),
        RestorePhase::Failed => recorded.or_else(|| failing_since(&status.conditions)),
        RestorePhase::Pending
        | RestorePhase::Resolving
        | RestorePhase::Restoring
        | RestorePhase::Unknown(_) => None,
    }
}

/// **Pure.** Everything the detail screen shows.
pub fn view_detail(r: &Restore) -> RestoreDetail {
    let status = r.status.as_ref();
    RestoreDetail {
        row: restore_row(r),
        source: status.and_then(|s| s.resolved.as_ref()).map(|resolved| {
            let owner_ns = r.metadata.namespace.as_deref().unwrap_or_default();
            RestoreSourceView {
                resolution: resolved.resolution.as_ref().map(resolution_label),
                // An absent ref namespace resolves against the Restore's own,
                // the way every other reference in this API does — so the SPA
                // gets a link it can follow rather than half a coordinate.
                snapshot: resolved.snapshot_ref.as_ref().map(|s| SnapshotRefView {
                    namespace: s.namespace.clone().unwrap_or_else(|| owner_ns.to_string()),
                    name: s.name.clone(),
                }),
                pinned_at: resolved.pinned_at.clone(),
                identity: resolved
                    .identity
                    .as_ref()
                    .map(kopiur_api::identity::identity_string),
            }
        }),
        selected_paths: r
            .spec
            .selection
            .as_ref()
            .map(|s| s.paths.clone())
            .unwrap_or_default(),
        target: status
            .and_then(|s| s.target.as_ref())
            .map(|t| RestoreTargetView {
                pvc: t.pvc_ref.as_ref().map(|p| p.name.clone()),
                pvc_prime: t.pvc_prime.clone(),
            }),
        conditions: conditions_view(status.map(|s| s.conditions.as_slice()).unwrap_or_default()),
        failure: status.and_then(|s| s.failure.as_ref()).map(failure_view),
        retry: status.and_then(retry_view),
        log_tail: status
            .and_then(|s| s.log_tail.as_deref())
            .map(|t| t.lines().map(redact_text).collect())
            .unwrap_or_default(),
    }
}

/// **Pure.** The retry record of a direct restore that has failed to reach its
/// repository at least once. A record with no counted failure is only the
/// "armed at launch" marker, which is not something to show.
///
/// A `Failed` restore has stopped retrying: it is final whatever its record
/// still says, so it never reports a next attempt.
fn retry_view(status: &kopiur_api::RestoreStatus) -> Option<RestoreRetryView> {
    let retry = status.retry.as_ref().filter(|r| r.attempts > 0)?;
    let stopped = match status.phase.as_ref() {
        Some(RestorePhase::Failed) => true,
        Some(
            RestorePhase::Pending
            | RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Unknown(_),
        )
        | None => false,
    };
    Some(RestoreRetryView {
        attempts: retry.attempts,
        stopped,
        next_attempt_at: retry.next_attempt_at.clone().filter(|_| !stopped),
        last_failure: retry
            .last_failure
            .as_ref()
            .map(|f| redact_text(&f.message))
            .filter(|m| !m.is_empty()),
    })
}

/// **Pure.** The display string for a pinned resolution outcome. Exhaustive, so
/// a third outcome cannot ship without the detail screen naming it.
fn resolution_label(outcome: &ResolutionOutcome) -> String {
    match outcome {
        ResolutionOutcome::Snapshot => "Snapshot",
        ResolutionOutcome::NoSnapshot => "NoSnapshot",
    }
    .to_string()
}

/// **Pure.** Per-PVC progress for a populator restore.
///
/// Sorted by PVC name so a fan-out's rows do not reshuffle between polls — the
/// underlying `claims` map is a `BTreeMap`, but the ordering is load-bearing for
/// the UI and is asserted rather than assumed.
fn claims_view(r: &Restore) -> Vec<RestoreClaimView> {
    let Some(status) = r.status.as_ref() else {
        return Vec::new();
    };
    let mut claims: Vec<RestoreClaimView> = status
        .claims
        .iter()
        .map(|(pvc, claim)| RestoreClaimView {
            pvc: pvc.clone(),
            // An unobserved claim is reported as `Pending` rather than blank:
            // the claim exists, and "we have not looked yet" is a state.
            phase: claim
                .phase
                .as_ref()
                .map(restore_claim_phase_label)
                .unwrap_or_else(|| "Pending".to_string()),
            message: claim.message.clone().or_else(|| claim.reason.clone()),
        })
        .collect();
    claims.sort_by(|a, b| a.pvc.cmp(&b.pvc));
    claims
}

/// `GET /api/v1/restores?namespace=`
async fn list(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<Vec<RestoreRow>>, ApiError> {
    let client = client_for(&app, &id)?;
    let items = app
        .source
        .list::<Restore>(&id, &client, q.namespace.as_deref())
        .await?;
    let mut rows: Vec<RestoreRow> = items.iter().map(|r| restore_row(r)).collect();
    rows.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(Json(rows))
}

/// `GET /api/v1/restores/{namespace}/{name}`
async fn detail(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((namespace, name)): UiPath<(String, String)>,
) -> Result<Json<RestoreDetail>, ApiError> {
    let client = client_for(&app, &id)?;
    let restore = app
        .source
        .get::<Restore>(&id, &client, Some(&namespace), &name)
        .await?
        .ok_or_else(|| {
            not_found(
                "Restore",
                Some(&namespace),
                &name,
                "It was deleted or renamed.",
                "restores",
            )
        })?;
    Ok(Json(view_detail(&restore)))
}

#[cfg(test)]
mod tests;
