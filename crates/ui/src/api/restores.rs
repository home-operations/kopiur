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

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get};

use chrono::{DateTime, Utc};

use kopiur_api::common::RepositoryRef;
use kopiur_api::consts::READY_CONDITION;
use kopiur_api::restore::{ResolutionOutcome, ResolvedRestore};
use kopiur_api::{Restore, RestorePhase, RestoreSource, Snapshot};
use kopiur_ops::conditions::{failing_since, transition_time};
use kopiur_ops::snapshots::{LoginRepositories, absolute, may_be_under_login};
use kopiur_ops::{OpsError, OpsErrorKind};
use kopiur_ui_model::views::{
    RestoreClaimView, RestoreDetail, RestoreRetryView, RestoreRow, RestoreSourceView,
    RestoreTargetView, SnapshotRefView,
};

use crate::AppState;
use crate::api::login_repositories;
use crate::api::problem::{ApiError, not_found};
use crate::api::repository_refs::listed_or_refused;
use crate::api::snapshots::failure_view;
use crate::api::{
    NamespaceQuery, UiPath, UiQuery, client_for, conditions_view, repo_ref_display,
    restore_claim_phase_label, restore_phase_view,
};
use crate::auth::CurrentIdentity;
use crate::auth::identity::Identity;
use crate::auth::redact::redact_text;
use crate::cache::Source;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/restores", get(list))
        .route("/restores/{namespace}/{name}", get(detail))
}

/// **Pure.** One restore as a table row. `source` is the `Snapshot`
/// [`missing_repository_source`] asked for, when the caller could read it.
pub fn restore_row(r: &Restore, source: Option<&Snapshot>) -> RestoreRow {
    let namespace = r.metadata.namespace.clone().unwrap_or_default();
    let status = r.status.as_ref();
    let resolved = status.and_then(|s| s.resolved.as_ref());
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
        repository: match recorded_repository(r) {
            Recorded::One(repository) => Some(repository),
            Recorded::Several => None,
            Recorded::Nothing => source.and_then(|s| source_repository(r, s)),
        },
        kopia_snapshot_id: resolved.and_then(|res| res.kopia_snapshot_id.clone()),
        // Never derived. The pin and `waitStartedAt` are both written before the
        // slot, security and credential gates, which can hold a run for hours.
        start_time: status
            .and_then(|s| s.timing.as_ref())
            .and_then(|t| t.start_time.clone()),
        end_time: ended_at(r).map(|t| t.to_rfc3339()),
        bytes_restored: progress.and_then(|p| p.bytes_restored),
        files_restored: progress.and_then(|p| p.files_restored),
        claims: claims_view(r),
        namespace,
    }
}

/// What a restore itself says about the repository it reads.
enum Recorded {
    /// It names one: the display form.
    One(String),
    /// Its claims read different repositories, so there is no one to show.
    Several,
    /// It names none.
    Nothing,
}

/// **Pure.** The repository the restore records: the pin, else the pin all its
/// claims share, else its spec. A populator with several claims has no pin of
/// its own.
fn recorded_repository(r: &Restore) -> Recorded {
    let owner_ns = r.metadata.namespace.as_deref();
    let display = |rr: &RepositoryRef| repo_ref_display(rr, owner_ns);
    let status = r.status.as_ref();
    let pin = |resolved: Option<&ResolvedRestore>| resolved?.repository.as_ref().map(display);

    if let Some(repository) = pin(status.and_then(|s| s.resolved.as_ref())) {
        return Recorded::One(repository);
    }
    let claims: BTreeSet<Option<String>> = status
        .map(|s| {
            s.claims
                .values()
                .map(|c| pin(c.resolved.as_ref()))
                .collect()
        })
        .unwrap_or_default();
    if claims.iter().flatten().count() > 1 {
        return Recorded::Several;
    }
    // A claim with no pin yet agrees with nothing.
    if let (1, Some(Some(repository))) = (claims.len(), claims.first()) {
        return Recorded::One(repository.clone());
    }
    match &r.spec.repository {
        Some(repository) => Recorded::One(display(repository)),
        None => Recorded::Nothing,
    }
}

/// **Pure.** The `Snapshot` (namespace, name) that knows the repository of a
/// restore that does not record one. Older operators pinned everything about the
/// source except its repository. `None` when the restore says, or when it names
/// no `Snapshot`: a policy's repositories today are not evidence of what an old
/// restore read.
///
/// Also `None` for a `Snapshot` in another namespace. A `?namespace=` list does
/// not read that namespace, so looking there from the detail alone would make
/// the two disagree about the same restore.
fn missing_repository_source(r: &Restore) -> Option<(String, String)> {
    match recorded_repository(r) {
        Recorded::One(_) | Recorded::Several => return None,
        Recorded::Nothing => {}
    }
    let pinned = r
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|res| res.snapshot_ref.as_ref())
        .map(|s| (s.namespace.as_ref(), &s.name));
    let named = || match &r.spec.source {
        RestoreSource::SnapshotRef(s) => Some((s.namespace.as_ref(), &s.name)),
        RestoreSource::FromPolicy(_) | RestoreSource::Identity(_) => None,
    };
    let (namespace, name) = pinned.or_else(named)?;
    let own = r.metadata.namespace.as_ref()?;
    (namespace.unwrap_or(own) == own).then(|| (own.clone(), name.clone()))
}

/// The repository `snapshot` is in, if it is still the one this restore read: a
/// `Snapshot` recreated under the same name can be in another repository.
fn source_repository(r: &Restore, snapshot: &Snapshot) -> Option<String> {
    let restored = r
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|res| res.kopia_snapshot_id.as_deref());
    let holds = snapshot
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .map(|s| s.kopia_snapshot_id.as_str());
    if restored.is_some() && restored != holds {
        return None;
    }
    let repository = kopiur_api::snapshot::repository_ref_for(snapshot)?;
    Some(repo_ref_display(
        &repository,
        snapshot.metadata.namespace.as_deref(),
    ))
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

/// **Pure.** Everything the detail screen shows. `logins` are the repositories that
/// record snapshots under a shared login, of those [`repository_to_check`] asked for.
pub fn view_detail(
    r: &Restore,
    source: Option<&Snapshot>,
    logins: &LoginRepositories,
) -> RestoreDetail {
    let status = r.status.as_ref();
    RestoreDetail {
        row: restore_row(r, source),
        source: status.and_then(|s| s.resolved.as_ref()).map(|resolved| {
            let owner_ns = r.metadata.namespace.as_deref().unwrap_or_default();
            let shown = resolved
                .identity
                .as_ref()
                .map(|id| logins.show(resolved.repository.as_ref(), owner_ns, id));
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
                identity: shown.as_ref().map(|s| s.identity.clone()),
                recorded_identity: shown.and_then(|s| s.recorded),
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

/// **Pure.** The repository that decides how the identity a restore reads is worded,
/// if its path could name a policy at all.
fn repository_to_check(r: &Restore) -> BTreeMap<String, RepositoryRef> {
    let owner_ns = r.metadata.namespace.as_deref().unwrap_or_default();
    r.status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .filter(|res| res.identity.as_ref().is_some_and(may_be_under_login))
        .and_then(|res| res.repository.as_ref())
        .map(|repository| absolute(repository, owner_ns))
        .into_iter()
        .collect()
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

/// **Pure.** The table: newest restore first. A `Restore` runs once, so its
/// creation is what "newest" means, and every one has it.
fn rows(restores: &[Arc<Restore>], snapshots: &[Arc<Snapshot>]) -> Vec<RestoreRow> {
    let by_name: BTreeMap<(&str, &str), &Snapshot> = snapshots
        .iter()
        .filter_map(|s| {
            let meta = &s.metadata;
            Some(((meta.namespace.as_deref()?, meta.name.as_deref()?), &**s))
        })
        .collect();
    let mut newest: Vec<&Arc<Restore>> = restores.iter().collect();
    newest.sort_by(|a, b| {
        let created = |r: &Restore| r.metadata.creation_timestamp.as_ref().map(|t| t.0);
        let name = |r: &Restore| (r.metadata.namespace.clone(), r.metadata.name.clone());
        created(b)
            .cmp(&created(a))
            .then_with(|| name(a).cmp(&name(b)))
    });
    newest
        .into_iter()
        .map(|r| {
            let source = missing_repository_source(r)
                .and_then(|(ns, name)| by_name.get(&(ns.as_str(), name.as_str())).copied());
            restore_row(r, source)
        })
        .collect()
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
    // Only for restores an older operator left without a repository, and only
    // for context: without the right to list Snapshots the rows still answer.
    let snapshots = if items.iter().any(|r| missing_repository_source(r).is_some()) {
        let listed = app
            .source
            .list::<Snapshot>(&id, &client, q.namespace.as_deref())
            .await;
        listed_or_refused(listed)?.unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(Json(rows(&items, &snapshots)))
}

/// The `Snapshot` [`missing_repository_source`] names. Context only, as in the
/// list: one that is gone, or that this caller may not read, is `None` and
/// leaves the repository blank.
async fn source_snapshot(
    source: &Source,
    id: &Identity,
    client: &kube::Client,
    restore: &Restore,
) -> Result<Option<Arc<Snapshot>>, OpsError> {
    let Some((ns, name)) = missing_repository_source(restore) else {
        return Ok(None);
    };
    match source.get::<Snapshot>(id, client, Some(&ns), &name).await {
        Ok(found) => Ok(found),
        Err(e) if e.kind() == OpsErrorKind::Forbidden => Ok(None),
        Err(e) => Err(e),
    }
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
    let source = source_snapshot(&app.source, &id, &client, &restore).await?;
    let wanted = repository_to_check(&restore);
    let logins = login_repositories::load(&app.source, &id, &client, &wanted).await;
    Ok(Json(view_detail(&restore, source.as_deref(), &logins)))
}

#[cfg(test)]
mod tests;
