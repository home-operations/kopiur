//! Resolving the snapshot ONE populator claim restores, including the
//! no-snapshot (deploy-or-restore) outcome.

use super::*;

/// Resolve ONE claim's restore source — its own kopia source path, its own pin,
/// its own `waitTimeout` window.
///
/// The per-PVC path is the #443 cross-volume fix: a `fromPolicy` restore of a
/// selector policy used to resolve `source_path: None`, which becomes the kopia
/// filter `user@host:` and matches EVERY member path, so one claim could be
/// filled with another volume's data. Deriving the path from the claimant
/// through [`kopiur_api::expand::restore_source_path`] closes that; an ambiguous
/// policy FAILS CLOSED on this claim rather than guessing.
pub(super) async fn resolve_claim_source(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    cc: &ClaimContext<'_>,
    cache: &mut PassCache,
    resolved_pin: &mut Option<ResolvedRestore>,
    source_path: &mut Option<String>,
) -> Result<ClaimResolution> {
    // Pinned once, never re-resolved (ADR §4.6), per claim.
    if let Some(decision) = cc.prev.and_then(claim_pinned_decision) {
        return Ok(match decision {
            Resolution::Snapshot(id) => {
                ClaimResolution::Restore(Box::new(RestoreSelection::Snapshot(id)))
            }
            Resolution::Deferred(sel) => {
                ClaimResolution::Restore(Box::new(RestoreSelection::Resolve(sel)))
            }
            Resolution::Empty => ClaimResolution::EmptyVolume,
        });
    }

    let target = kopiur_api::snapshot::PvcTargetRef {
        namespace: namespace.to_string(),
        name: cc.consumer_name.clone(),
    };
    let window = claim_wait_window(cc.prev, chrono::Utc::now().timestamp());
    let outcome = match resolve_snapshot(
        ctx,
        restore,
        namespace,
        window.anchor(),
        Some(&target),
        cache,
    )
    .await?
    {
        SourceResolution::Resolved(outcome) => outcome,
        // Fail CLOSED: the policy names no single volume for this claim, so
        // restoring anything would be a guess — quite possibly with another
        // volume's data. Scoped to THIS claim; siblings are unaffected.
        SourceResolution::Ambiguous(msg) => {
            return Ok(ClaimResolution::Parked(Box::new(ClaimOutcome {
                record: cc.record(
                    RestoreClaimPhase::Failed,
                    ClaimReason::SourcePathAmbiguous,
                    msg,
                ),
                requeue: 300,
                event: None,
                after_patch: None,
            })));
        }
    };
    match outcome {
        Some(ResolveOutcome::Pinned(res)) => {
            *source_path = res
                .identity
                .as_ref()
                .and_then(|i| i.source_path.clone())
                .or_else(|| source_path.clone());
            *resolved_pin = Some(ResolvedRestore {
                resolution: Some(ResolutionOutcome::Snapshot),
                kopia_snapshot_id: Some(res.kopia_snapshot_id.clone()),
                snapshot_ref: res.snapshot_ref,
                repository: pinned_repository(ctx, restore, namespace).await?,
                pinned_at: Some(chrono::Utc::now().to_rfc3339()),
                identity: res.identity,
            });
            Ok(ClaimResolution::Restore(Box::new(
                RestoreSelection::Snapshot(res.kopia_snapshot_id),
            )))
        }
        // Object stores can't be listed in-process: the mover resolves
        // "latest"/offset/asOf in-Job and pins `status.claims.<pvc>.resolved`
        // itself, so the controller does NOT pin here.
        Some(ResolveOutcome::Deferred(sel)) => {
            *source_path = sel.source_path.clone();
            Ok(ClaimResolution::Restore(Box::new(
                RestoreSelection::Resolve(sel),
            )))
        }
        None => {
            let on_missing = on_missing_for(ctx, restore, namespace, cache).await?;
            Ok(no_snapshot_for_claim(
                restore,
                cc,
                window,
                on_missing,
                resolved_pin,
            ))
        }
    }
}

/// No snapshot matched this claim's source: keep waiting while its own
/// `waitTimeout` window is open, then honor `onMissingSnapshot` exhaustively.
///
/// The window is PER CLAIM ([`claim_wait_window`]) because claimants appear at
/// different times — a sibling created an hour after the first is owed its own
/// full window, not the remains of the first one's.
fn no_snapshot_for_claim(
    restore: &Restore,
    cc: &ClaimContext<'_>,
    window: WaitWindow,
    on_missing: OnMissingSnapshot,
    resolved_pin: &mut Option<ResolvedRestore>,
) -> ClaimResolution {
    let wait_timeout = restore
        .spec
        .policy
        .as_ref()
        .and_then(|p| p.wait_timeout.as_deref());
    let now = chrono::Utc::now().timestamp();
    if let Some(remaining) = wait_remaining_secs(window.anchor(), wait_timeout, now) {
        let (_, msg, requeue) = wait_park_report(window, wait_timeout, remaining);
        return ClaimResolution::Parked(Box::new(ClaimOutcome {
            record: cc.record(
                RestoreClaimPhase::Pending,
                ClaimReason::WaitingForSnapshot,
                format!("claiming PVC `{}`: {msg}", cc.consumer_name),
            ),
            requeue,
            event: None,
            after_patch: None,
        }));
    }
    match on_missing {
        OnMissingSnapshot::Fail => ClaimResolution::Parked(Box::new(ClaimOutcome {
            record: cc.record(
                RestoreClaimPhase::Failed,
                ClaimReason::SnapshotNotFound,
                format!(
                    "no snapshot matched the restore source for claiming PVC `{}` before \
                     waitTimeout expired. Fix: correct spec.source (or create the snapshot), \
                     then re-create that PVC",
                    cc.consumer_name
                ),
            ),
            requeue: 300,
            event: None,
            after_patch: None,
        })),
        // Deploy-or-restore. We are about to provision the empty volume, so NOW
        // the decision is real and must be pinned: a snapshot that appears LATER
        // must never restore over it (ADR §4.6). Pinning any earlier would also
        // pin a pass that provisioned nothing.
        OnMissingSnapshot::Continue => {
            *resolved_pin = Some(ResolvedRestore {
                resolution: Some(ResolutionOutcome::NoSnapshot),
                pinned_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            });
            ClaimResolution::EmptyVolume
        }
    }
}
