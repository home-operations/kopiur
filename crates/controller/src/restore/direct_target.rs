//! The direct-target path up to the mover launch: source resolution, the pin, and
//! the source-path-ambiguity stall.

use super::*;

/// Resolve and dispatch a restore with an EXPLICIT target (`target.pvc` /
/// `target.pvcRef`): open the `waitTimeout` window, resolve the source once, pin
/// it to the top-level `status.resolved`, and hand it to
/// [`drive_direct_restore`].
///
/// Split out of `reconcile_inner` by #443: this whole block used to run for a
/// populator too, writing a Restore-level `Resolving` + `status.resolved` before
/// the target dispatch. A fanned-out populator has no single resolution to pin,
/// so it bypasses this entirely and resolves inside [`resolve_claim_source`],
/// once per claim.
pub(super) async fn drive_direct_target(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
) -> Result<Action> {
    // The PVC this restore fills — and, since #443, the PVC its per-PVC kopia
    // source path is derived from. A direct restore against a `pvcSelector`
    // policy carried the SAME cross-volume hazard as the populator: a pathless
    // identity matches the newest snapshot of ANY member. Exhaustive over
    // `RestoreTarget`.
    // `None` for a stream target: it fills no volume, so there is nothing to
    // derive a per-PVC path from — the identity is the policy's own
    // `/stream/<fileName>` (see `from_policy_lookup`).
    let source_target: Option<kopiur_api::snapshot::PvcTargetRef> = match &restore.spec.target {
        RestoreTarget::Pvc(t) => Some(kopiur_api::snapshot::PvcTargetRef {
            namespace: namespace.to_string(),
            name: t.name.clone(),
        }),
        RestoreTarget::PvcRef(r) => Some(kopiur_api::snapshot::PvcTargetRef {
            namespace: r.namespace.clone().unwrap_or_else(|| namespace.to_string()),
            name: r.name.clone(),
        }),
        RestoreTarget::StreamExec(_) => None,
        RestoreTarget::Populator(_) => {
            return Err(Error::Invariant(
                "DirectTarget restore reached with a populator target (should route to \
                 AwaitingClaim)"
                    .into(),
            ));
        }
    };
    let mut cache = PassCache::default();

    // #380: the `waitTimeout` window opens HERE — on the first pass that gets past the
    // readiness gate — not at the Restore's creation. The returned window carries the
    // anchor in effect for THIS pass, and is what the wait below is measured from: the
    // freshly stamped value rather than a re-read of `restore`, because the pass that
    // OPENS the window is exactly the pass that must not measure it from creation.
    let wait_window = ensure_wait_anchor(restore, api, namespace, name).await?;

    let on_missing = effective_on_missing(
        restore
            .spec
            .policy
            .as_ref()
            .and_then(|p| p.on_missing_snapshot),
        &restore.spec.source,
    );

    // ADR §4.6: the resolution is pinned ONCE and never re-resolved — a restore must
    // not silently retarget when newer snapshots appear mid-flight. The pinned decision
    // is a snapshot id OR a deliberate "no snapshot, deploy-or-restore" (`Resolution`);
    // `pinned_decision` reads it (incl. legacy pins written before the
    // `resolution` field existed), returning `None` only when the source still
    // has to be resolved.
    let resolved = restore.status.as_ref().and_then(|s| s.resolved.as_ref());
    // The resolution this pass dispatches under: the stored pin, or the one
    // pinned just below (which `restore` in hand does not show yet). Carried to
    // the mover's stale-id heal anchor.
    let mut effective_pin = resolved.cloned();

    let decision = match pinned_decision(resolved) {
        Some(d) => d,
        None => {
            // The per-PVC derivation can refuse (a selector policy that names no
            // single volume for this target). Fail CLOSED and terminally rather
            // than restoring under a pathless identity — see #443.
            let outcome = match resolve_snapshot(
                ctx,
                restore,
                namespace,
                wait_window.anchor(),
                source_target.as_ref(),
                &mut cache,
            )
            .await?
            {
                SourceResolution::Resolved(outcome) => outcome,
                SourceResolution::Ambiguous(msg) => {
                    return stall_source_path_ambiguous(restore, api, name, &msg).await;
                }
            };
            match outcome {
                Some(ResolveOutcome::Pinned(res)) => {
                    // Pin the FULL resolution (outcome + id + provenance + timestamp) exactly
                    // once; the no-pin check above makes this a single write, so it cannot
                    // churn status.
                    // Built ONCE, typed: the status patch is its serialization and the
                    // same value rides to the dispatch (heal anchor), so the two copies
                    // cannot drift.
                    let pin = ResolvedRestore {
                        resolution: Some(ResolutionOutcome::Snapshot),
                        kopia_snapshot_id: Some(res.kopia_snapshot_id.clone()),
                        snapshot_ref: res.snapshot_ref,
                        repository: pinned_repository(ctx, restore, namespace).await?,
                        pinned_at: Some(chrono::Utc::now().to_rfc3339()),
                        identity: res.identity,
                    };
                    let mut status = restore_ready_status(
                        restore,
                        RestorePhase::Resolving,
                        RESTORE_SOURCE_RESOLVED_REASON,
                        "the restore source resolved to a concrete kopia snapshot \
                         (pinned to status.resolved)",
                    );
                    status["resolved"] = serde_json::to_value(&pin)?;
                    io::patch_status(api, name, status).await?;
                    effective_pin = Some(pin);
                    Resolution::Snapshot(res.kopia_snapshot_id)
                }
                // Object stores can't be listed in-process, so the controller resolves
                // only the identity and defers snapshot selection to the mover Job. Do
                // NOT pin here — the mover pins `status.resolved` once it resolves
                // "latest"/offset/asOf (or NoSnapshot under Continue). The driver's
                // job-exists guard makes re-dispatch across requeues idempotent while
                // unpinned, so the pin-once invariant holds (a one-shot Restore is
                // terminal after the Job, and never re-resolves).
                Some(ResolveOutcome::Deferred(sel)) => Resolution::Deferred(sel),
                None => {
                    // No snapshot matched. While the `waitTimeout` window (opened when this
                    // restore could first proceed — `ensure_wait_anchor`) is open, keep
                    // waiting instead of giving up — `onMissingSnapshot` applies only once
                    // the window closes (ADR §4.6 G7).
                    let now = chrono::Utc::now().timestamp();
                    let wait_timeout = restore
                        .spec
                        .policy
                        .as_ref()
                        .and_then(|p| p.wait_timeout.as_deref());
                    if let Some(remaining) =
                        wait_remaining_secs(wait_window.anchor(), wait_timeout, now)
                    {
                        // Report the REAL blocker, at the cadence that state deserves
                        // (`wait_park_report`, pure + exhaustive). Static messages (no
                        // countdown): an identical re-patch is a server-side no-op, so
                        // polling here cannot churn status.
                        let (reason, msg, requeue) =
                            wait_park_report(wait_window, wait_timeout, remaining);
                        let conditions = io::upsert_condition(
                            &existing_conditions(restore),
                            "Resolved",
                            false,
                            reason,
                            &msg,
                            restore.metadata.generation,
                        );
                        io::patch_status(
                            api,
                            name,
                            restore_ready_status_on(
                                restore,
                                &conditions,
                                RestorePhase::Pending,
                                reason,
                                &msg,
                            ),
                        )
                        .await?;
                        return Ok(Action::requeue(std::time::Duration::from_secs(requeue)));
                    }
                    // Window closed (or none configured): honor the closed enum exhaustively.
                    match on_missing {
                        OnMissingSnapshot::Fail => {
                            let msg = "no snapshot matched the restore source before waitTimeout \
                                       expired. Fix: correct spec.source (or create the \
                                       snapshot), then create a new Restore";
                            let conditions = io::upsert_condition(
                                &existing_conditions(restore),
                                "Resolved",
                                false,
                                RESTORE_SNAPSHOT_NOT_FOUND_REASON,
                                msg,
                                restore.metadata.generation,
                            );
                            io::patch_status(
                                api,
                                name,
                                restore_ready_status_on(
                                    restore,
                                    &conditions,
                                    RestorePhase::Failed,
                                    RESTORE_SNAPSHOT_NOT_FOUND_REASON,
                                    msg,
                                ),
                            )
                            .await?;
                            return Err(Error::MissingDependency(
                                "no snapshot matched restore source".into(),
                            ));
                        }
                        // Deploy-or-restore: no snapshot, so the volume comes up empty. Do NOT
                        // complete-and-return here — fall through to the target driver, which
                        // provisions the empty volume (an empty prime PVC for a populator; an
                        // empty `target.pvc` for a direct restore). The decision is pinned
                        // below so a later-appearing snapshot never retargets it (ADR §4.6).
                        OnMissingSnapshot::Continue => Resolution::Empty,
                    }
                }
            }
        }
    };

    // Dispatch the decision to the target driver. Exhaustive over `Resolution`, so a new
    // variant must be handled before it compiles. The mover work is a concrete id, an
    // in-Job selector, or nothing (the deploy-or-restore empty volume — the only case
    // that skips the mover).
    let selection = match decision {
        Resolution::Snapshot(id) => Some(RestoreSelection::Snapshot(id)),
        Resolution::Deferred(sel) => Some(RestoreSelection::Resolve(sel)),
        Resolution::Empty => None,
    };
    // A direct restore always acts on its decision, so pin an empty outcome here.
    if selection.is_none() {
        pin_no_snapshot(api, restore, name).await?;
    }
    drive_direct_restore(
        ctx,
        restore,
        api,
        namespace,
        name,
        selection.as_ref(),
        effective_pin.as_ref(),
        source_target.as_ref(),
    )
    .await
}

/// Fail a DIRECT-target restore whose per-PVC kopia source path could not be
/// derived (#443) — a one-shot terminal `Failed`, consistent with the
/// reconciler's contract for every other direct-restore failure.
///
/// A SPEC problem, not a missing object: the `Restore` and the `SnapshotPolicy`
/// are each valid, but together they name no single volume for this target, and
/// restoring under a pathless identity would take the newest snapshot of any
/// member — i.e. quite possibly another volume's data. So it fails closed. The
/// message ([`direct_source_path_ambiguous_message`]) tells the user to create
/// a NEW `Restore` with `source.fromPolicy.sourcePath` set: `Failed` is terminal
/// at the reconcile guard for a direct target, so a spec edit is never re-read
/// (review wave 2, finding 9 — the previous text promised exactly that).
async fn stall_source_path_ambiguous(
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
    ambiguity: &str,
) -> Result<Action> {
    let msg = direct_source_path_ambiguous_message(&restore.spec.source, ambiguity);
    let conditions = io::upsert_condition(
        &existing_conditions(restore),
        "Resolved",
        false,
        SOURCE_PATH_AMBIGUOUS_REASON,
        &msg,
        restore.metadata.generation,
    );
    io::patch_status(
        api,
        name,
        restore_ready_status_on(
            restore,
            &conditions,
            RestorePhase::Failed,
            SOURCE_PATH_AMBIGUOUS_REASON,
            &msg,
        ),
    )
    .await?;
    tracing::warn!(restore = %name, "{msg}");
    // Terminal: the same slow heartbeat every other terminal direct restore
    // takes (`steady_terminal_restore`).
    Ok(Action::requeue(std::time::Duration::from_secs(600)))
}

/// Durably pin the deploy-or-restore "no snapshot" decision, so a snapshot that appears
/// LATER can never silently restore over the volume we are about to provision empty
/// (ADR §4.6). Idempotent: an already-`NoSnapshot` resolution is left alone.
///
/// Pinned at the point of USE, not at resolution. A populator that turns out to have
/// nothing to populate (its claiming PVC is already bound — #233) must never record "this
/// restore decided to come up empty", because that pin outlives the no-op: the user then
/// follows the documented fix, re-creates the claim to get a real restore, and
/// `pinned_decision` hands back `Empty` from the pin — provisioning an EMPTY volume and
/// silently never restoring their data. Only a pass that actually provisions may pin.
async fn pin_no_snapshot(api: &Api<Restore>, restore: &Restore, name: &str) -> Result<()> {
    if restore
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.resolution)
        == Some(ResolutionOutcome::NoSnapshot)
    {
        return Ok(());
    }
    let mut pin = serde_json::json!({ "pinnedAt": chrono::Utc::now().to_rfc3339() });
    pin["resolution"] = serde_json::to_value(ResolutionOutcome::NoSnapshot)?;
    io::patch_status(api, name, serde_json::json!({ "resolved": pin })).await
}
