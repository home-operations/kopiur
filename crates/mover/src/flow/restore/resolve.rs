//! In-Job resolution of an object-store restore source (`fromPolicy` /
//! `identity`-without-id): list, pick, pin, restore.

use std::time::Duration;

use kopiur_api::common::ResolvedIdentity;
use kopiur_api::repository::CatalogVisibility;
use kopiur_kopia::{ReadSession, SnapshotSource, filter_as_of, pick_offset};
use tracing::{info, warn};

use kopiur_mover::error::{KopiaOp, MoverError, RestoreError, Result};
use kopiur_mover::resolve::resolved_identity_of;
use kopiur_mover::status::{StatusReporter, StatusUpdate};
use kopiur_mover::workspec::{RestoreOp, RestoreSelector};

use crate::flow::connect::FlowRoute;
use crate::flow::restore::restore_snapshot;

/// Resolve an object-store restore source in-Job and restore it. The controller
/// can only list filesystem repos in-process, so `fromPolicy`/`identity`-without-id
/// defer the listing here, where the mover reaches every backend.
///
/// Determinism + durability: a snapshot a PRIOR pod attempt already pinned to
/// `status.resolved` is reused verbatim (so a Job retry never re-resolves to a
/// different "latest"); a fresh resolution is pinned BEFORE the restore runs (so
/// the choice survives a later terminal-PATCH failure and the controller adopts
/// it as the pin-once record). When nothing matches yet, re-list until the
/// `waitTimeout` deadline (an absolute instant the controller anchored at the
/// Restore's creation) passes, then apply `onMissingSnapshot` — `Continue` leaves
/// the target empty (deploy-or-restore), `Fail` errors.
pub(crate) async fn resolve_and_restore<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    sel: &RestoreSelector,
    reporter: &StatusReporter,
) -> Result<StatusUpdate> {
    let filter = selector_filter(sel);

    if let Some(update) = restore_prior_pin(client, op, sel, &filter, reporter).await? {
        return Ok(update);
    }

    let cutoff = parse_as_of(sel)?;
    let deadline = wait_deadline(sel);

    loop {
        if let Some(entry) = list_selected(client, &filter, cutoff, sel.offset).await? {
            return pin_and_restore(client, op, sel, &filter, reporter, &entry).await;
        }
        if !wait_before_relisting(deadline, &filter).await {
            break;
        }
    }
    honor_on_missing(sel, &filter, R::VISIBILITY, reporter).await
}

/// Reuse a snapshot a prior attempt of THIS Job already pinned, so a pod retry
/// restores the same id rather than re-resolving "latest" to a snapshot that
/// appeared since (the controller never pins the deferred path, so a non-empty
/// resolved here can only be the mover's own pre-restore pin). `None` when
/// nothing was pinned yet.
async fn restore_prior_pin<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    sel: &RestoreSelector,
    filter: &SnapshotSource,
    reporter: &StatusReporter,
) -> Result<Option<StatusUpdate>> {
    if let Some(prior) = reporter.resolved().await
        && let Some(id) = prior.kopia_snapshot_id.as_deref()
    {
        info!(
            snapshot = %id,
            identity = %filter.identity(),
            "reusing the snapshot pinned by a prior attempt; restoring",
        );
        let restored_id = restore_snapshot(client, op, id).await?;
        let identity = prior.identity.unwrap_or_else(|| ResolvedIdentity {
            username: sel.username.clone(),
            hostname: sel.hostname.clone(),
            source_path: sel.source_path.clone(),
        });
        return Ok(Some(StatusUpdate::completed_resolved(
            &restored_id,
            identity,
            chrono::Utc::now(),
        )));
    }
    Ok(None)
}

/// Absolute wall-clock deadline (anchored at the Restore's creation by the
/// controller), so the wait matches the snapshotRef path and is stable across
/// pod restarts. Defensive parse; unparseable ⇒ resolve once, no wait.
fn wait_deadline(sel: &RestoreSelector) -> Option<chrono::DateTime<chrono::Utc>> {
    sel.wait_deadline
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// A snapshot matched: pin the choice, then restore it.
async fn pin_and_restore<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    sel: &RestoreSelector,
    filter: &SnapshotSource,
    reporter: &StatusReporter,
    entry: &kopiur_kopia::SnapshotListEntry,
) -> Result<StatusUpdate> {
    use kopiur_api::restore::{ResolutionOutcome, ResolvedRestore};

    info!(
        snapshot = %entry.id,
        identity = %filter.identity(),
        offset = sel.offset,
        "resolved restore source to a snapshot; restoring",
    );
    let identity = resolved_identity_of(&entry.source);
    // Pin the choice BEFORE restoring: a retry reuses it (above), the
    // controller adopts it as pin-once, and it survives a failed terminal
    // PATCH (best-effort; logged on failure).
    reporter
        .pin_resolved(&ResolvedRestore {
            resolution: Some(ResolutionOutcome::Snapshot),
            kopia_snapshot_id: Some(entry.id.clone()),
            identity: Some(identity.clone()),
            repository: op.repository.clone(),
            pinned_at: Some(chrono::Utc::now().to_rfc3339()),
            ..Default::default()
        })
        .await;
    let restored_id = restore_snapshot(client, op, &entry.id).await?;
    Ok(StatusUpdate::completed_resolved(
        &restored_id,
        identity,
        chrono::Utc::now(),
    ))
}

/// No match yet: keep waiting until the deadline truly passes. Sleep the
/// lesser of POLL and the time left, so a sub-POLL window still waits (not
/// zero) and a longer one isn't cut short by up to POLL. `false` once the
/// window has closed (or no wait is configured) — stop re-listing.
async fn wait_before_relisting(
    deadline: Option<chrono::DateTime<chrono::Utc>>,
    filter: &SnapshotSource,
) -> bool {
    const POLL: Duration = Duration::from_secs(10);

    match deadline {
        Some(d) => {
            let now = chrono::Utc::now();
            if now >= d {
                return false;
            }
            let remaining = (d - now).to_std().unwrap_or(POLL).min(POLL);
            info!(
                identity = %filter.identity(),
                "no snapshot matched the restore source yet; re-listing after a short wait",
            );
            tokio::time::sleep(remaining).await;
            true
        }
        None => false,
    }
}

/// Window closed (or no wait configured): honor onMissingSnapshot exhaustively.
async fn honor_on_missing(
    sel: &RestoreSelector,
    filter: &SnapshotSource,
    visibility: CatalogVisibility,
    reporter: &StatusReporter,
) -> Result<StatusUpdate> {
    use kopiur_api::restore::{ResolutionOutcome, ResolvedRestore};

    match sel.on_missing {
        kopiur_api::restore::OnMissingSnapshot::Continue => {
            match visibility {
                CatalogVisibility::Full => info!(
                    identity = %filter.identity(),
                    "no snapshot matched the restore source; onMissingSnapshot=Continue, leaving \
                     the target empty",
                ),
                CatalogVisibility::AclScoped => warn!(
                    identity = %filter.identity(),
                    "no snapshot matched the restore source; onMissingSnapshot=Continue, leaving \
                     the target empty. If there is one, the kopia server hides it: allow this \
                     login to read the snapshots of this identity",
                ),
            }
            // Pin the empty outcome before completing, for the same durability/
            // adoption reasons as the snapshot case.
            reporter
                .pin_resolved(&ResolvedRestore {
                    resolution: Some(ResolutionOutcome::NoSnapshot),
                    pinned_at: Some(chrono::Utc::now().to_rfc3339()),
                    ..Default::default()
                })
                .await;
            Ok(StatusUpdate::completed_empty(chrono::Utc::now()))
        }
        kopiur_api::restore::OnMissingSnapshot::Fail => Err(no_snapshot(visibility, filter).into()),
    }
}

/// The error for "nothing matched", given what a listing shows.
pub(crate) fn no_snapshot(visibility: CatalogVisibility, filter: &SnapshotSource) -> RestoreError {
    let identity = filter.identity();
    match visibility {
        CatalogVisibility::Full => RestoreError::RestoreNoSnapshot { identity },
        CatalogVisibility::AclScoped => RestoreError::RestoreNoVisibleSnapshot { identity },
    }
}

/// The kopia listing filter a [`RestoreSelector`] names (no path ⇒ the whole
/// identity).
pub(crate) fn selector_filter(sel: &RestoreSelector) -> SnapshotSource {
    SnapshotSource {
        host: sel.hostname.clone(),
        user_name: sel.username.clone(),
        path: sel.source_path.clone().unwrap_or_default(),
    }
}

/// The selector's `asOf` cutoff. The webhook validates it at admission; this
/// re-parses defensively and STRICTLY: an invalid `asOf` is the terminal
/// [`RestoreError::RestoreAsOfInvalid`], never "no cutoff" (which would restore
/// the latest snapshot instead of the requested point in time).
pub(crate) fn parse_as_of(sel: &RestoreSelector) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
    sel.as_of
        .as_deref()
        .map(|s| {
            chrono::DateTime::parse_from_rfc3339(s)
                .map(|t| t.with_timezone(&chrono::Utc))
                .map_err(|e| {
                    RestoreError::RestoreAsOfInvalid {
                        as_of: s.to_string(),
                        message: e.to_string(),
                    }
                    .into()
                })
        })
        .transpose()
}

/// Pick the selected snapshot out of a listing: newest-first, then the
/// point-in-time cutoff, then the offset (0 = latest).
pub(crate) fn pick_selected(
    mut list: Vec<kopiur_kopia::SnapshotListEntry>,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    offset: i64,
) -> Option<kopiur_kopia::SnapshotListEntry> {
    list.sort_by_key(|e| std::cmp::Reverse(e.end_time));
    pick_offset(filter_as_of(list, cutoff), offset)
}

/// List `filter`'s snapshots and [`pick_selected`] one.
pub(crate) async fn list_selected<R: FlowRoute>(
    client: &ReadSession<R>,
    filter: &SnapshotSource,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    offset: i64,
) -> Result<Option<kopiur_kopia::SnapshotListEntry>> {
    let list = client
        .snapshot_list(Some(filter))
        .await
        .map_err(|source| MoverError::Kopia {
            op: KopiaOp::RestoreSnapshotList,
            source,
        })?;
    Ok(pick_selected(list, cutoff, offset))
}
