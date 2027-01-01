//! The restore mover's effective securityContext: the resolve (explicit,
//! inherited from a workload, or replayed from the backup's recorded identity),
//! the #464 inherit-hold heal, the `moverDefaults` merge, the privileged-mover
//! gate, and the advisory reports on what was resolved.
//!
//! The steps in [`admit_mover_security`] run in source order, and the ORDER is
//! load-bearing: `io::tests::the_inherit_heal_precedes_every_non_terminal_gate_it_could_shadow`
//! scans this file and pins it.

use super::*;

/// Resolve, gate and report the restore mover's security context, returning
/// the fully-merged mover spec (`hardened ⊂ moverDefaults ⊂ recipe`) that both
/// the privileged gate and the Job run on.
pub(super) async fn admit_mover_security(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
) -> Result<kopiur_api::common::ResolvedMover> {
    let (recorded_source, mover_security) = resolve_security_contexts(l).await?;
    let resolved_mover = merged_mover(l, repo, &mover_security).await;
    // #832: a recipe's tolerations cannot widen where an operator-namespace pod runs.
    let central_ns = match &l.dispatch.site {
        io::RestoreSite::InNamespace => None,
        io::RestoreSite::Central { namespace } => Some(namespace.as_str()),
    };
    io::refuse_central_recipe_tolerations(
        l.restore.spec.mover.as_ref(),
        &format!("Restore `{}/{}`", l.namespace, l.name),
        central_ns,
    )?;
    refuse_unpermitted_privileged(l, repo, &resolved_mover).await?;
    // Permitted: clear any stale `MoverPermitted=False` from a prior reconcile.
    // Live-based (see `io::clear_work_condition_if_stale`) — the #464 heal ran
    // above and this patch replaces the array it wrote. `StaleCheck::Live`: the
    // start-of-pass store copy may predate our own `MoverPermitted=False` echo, and
    // a clear skipped here is never revisited once the Job exists (#194).
    io::clear_work_condition_if_stale(
        l.api,
        l.restore,
        io::StaleCheck::Live,
        MOVER_PERMITTED_CONDITION,
        "Permitted",
        "the mover is permitted in this namespace",
    )
    .await?;
    report_inherit_outcome(l, &mover_security.outcome, recorded_source.as_ref()).await;

    // Restore-direction securityContext (positive-only): confirm `True` when the future
    // consumer of the target PVC can read what the mover writes (matching UID / shared fsGroup
    // on the fresh volume). Never writes `False` — restore has no certain signal, so the
    // advisory negative lives in the admission warning. Never fatal.
    // PVC-only: the assessment compares the mover's identity against the FUTURE
    // consumer of the target volume. A stream destination writes no volume, so
    // there is no consumer and nothing to assess.
    if let Some(target_pvc) = l.dispatch.pvc() {
        assess_restore_security_context(
            l.namespace,
            l.restore,
            target_pvc,
            &resolved_mover.security_context,
            resolved_mover.pod_security_context.as_ref(),
            l.ctx,
        )
        .await;
    }
    Ok(resolved_mover)
}

/// Resolve the restore mover's EFFECTIVE security context once (explicit, inherited
/// from a workload pod via `inheritSecurityContextFrom`, or replayed from the
/// backup's RECORDED identity via `inheritSecurityContextFrom.snapshot`). Both the
/// gate and the Job use it, so an inherited/recorded root context is gated like an
/// explicit one.
///
/// The recorded-identity source resolves FIRST (a no-op `None` unless the mover uses
/// the `snapshot` variant): the Snapshot CR's `status.recorded` — direct for
/// `snapshotRef`, via the CR-catalog search for `fromPolicy`/`identity`. Its
/// `MissingDependency` holds are permanent-SHAPED (a pre-feature snapshot or a
/// catalog scan that has not landed yet), so they are surfaced as an explicit
/// `SecurityContextInherited=False`/`MissingRecordedIdentity` condition + Event and
/// requeued on the slow structural cadence (300s) instead of the fast transient one
/// — a bare `?` here would hot-loop a generic error with no condition.
async fn resolve_security_contexts(
    l: &Launch<'_>,
) -> Result<(
    Option<io::SnapshotRecordedSource>,
    io::ResolvedMoverSecurity,
)> {
    let (ctx, restore, api, namespace) = (l.ctx, l.restore, l.api, l.namespace);
    // The concrete kopia id this dispatch restores, when there is one — the meta
    // reader uses it to select the SAME catalog row the resolution pinned, so the
    // replayed identity always belongs to the snapshot actually being restored.
    let dispatch_pinned_id = match l.selection {
        RestoreSelection::Snapshot(id) => Some(id.as_str()),
        RestoreSelection::Resolve(_) => None,
    };
    let recorded_source = match snapshot_recorded_source(
        ctx,
        restore,
        namespace,
        dispatch_pinned_id,
        l.dispatch.source_target.as_ref(),
    )
    .await
    {
        Ok(s) => s,
        Err(Error::MissingDependency(msg) | Error::MissingRecordedIdentity(msg)) => {
            report_missing_recorded_identity(restore, api, &msg, ctx).await?;
            return Err(Error::MissingRecordedIdentity(msg));
        }
        Err(e) => return Err(e),
    };
    // Restore has no backup *source* PVC; `pvcConsumer` is backup-only (validator-rejected
    // for restore), so pass None.
    let mover_security = match io::resolve_mover_security_contexts(
        &ctx.client,
        namespace,
        restore.spec.mover.as_ref(),
        None,
        recorded_source.as_ref(),
    )
    .await
    {
        Ok(s) => s,
        // The snapshot-inherit hold: the matched CR carries no `status.recorded` AND the
        // explicit context pins no fallback identity (the resolver reports a `Fallback`
        // outcome instead when it does — that path stays reported as today). Same
        // explicit condition + slow requeue as above. Guarded on `recorded_source` so a
        // live-pod inherit's MissingDependency (workload scaled to zero) keeps its
        // existing fast-transient propagation.
        Err(Error::MissingDependency(msg)) if recorded_source.is_some() => {
            report_missing_recorded_identity(restore, api, &msg, ctx).await?;
            return Err(Error::MissingRecordedIdentity(msg));
        }
        // The LIVE-pod inherit hold (#464): `workloadSelector`/`pvcConsumer` resolved no
        // securityContext at all AND the recipe pins no fallback identity. Its own
        // registered gate (`SecurityContextResolved=False`, naming the selector) and the
        // same slow structural requeue — distinct from the advisory
        // `SecurityContextInherited` report above, which only ever describes a run that
        // PROCEEDED.
        Err(Error::InheritSourceMissing(msg)) => {
            io::park_on_inherit_source_missing(api, restore, ctx, &msg).await?;
            return Err(Error::InheritSourceMissing(msg));
        }
        Err(e) => return Err(e),
    };
    // The hold's healing half (#464), the instant the resolve that parks it SUCCEEDS.
    // Mirrors the Snapshot side, for the same reason and with the same safety argument:
    // `doctor` (`first_gate`) returns on the FIRST registered `Fail` row of an append-only
    // array, so a stale `SecurityContextResolved=False` written earliest outranks every
    // later gate forever — including the readiness gate's `Held` arm, which parks
    // non-terminally with no registered row of its own and returns long before the old heal
    // site. Every conditions writer past this point seeds from a live re-read (the
    // `MoverOutcome` arms, the inherit/compat reporters, the clears below, and the
    // populator's `plan::fanout_status`), which is what makes the heal durable.
    // `io::tests::the_inherit_heal_precedes_every_non_terminal_gate_it_could_shadow`
    // pins the ordering half.
    io::heal_inherit_source_missing(api, restore).await?;
    Ok((recorded_source, mover_security))
}

/// Field-wise merge the repository's moverDefaults under the recipe's effective
/// contexts/resources/cache (`hardened ⊂ moverDefaults ⊂ recipe`, ADR-0004 §1/§2).
/// The gate and the Job both run on the MERGED result.
async fn merged_mover(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
    mover_security: &io::ResolvedMoverSecurity,
) -> kopiur_api::common::ResolvedMover {
    let restore = l.restore;
    let (effective_sc, effective_pod_sc) = mover_security.contexts.clone();
    let privileged_mode = restore.spec.mover.as_ref().and_then(|m| m.privileged_mode);

    let resolved_mover = kopiur_api::common::resolve_mover_spec_with_contexts(
        repo.mover_defaults.as_ref(),
        restore.spec.mover.as_ref(),
        effective_sc.as_ref(),
        effective_pod_sc.as_ref(),
    );
    // `privilegedMode` grants a ROOT restore (`runAsUser: 0`, set by the user — it never
    // changes the UID) CHOWN/DAC_OVERRIDE/FOWNER/FSETID so it can write anywhere in the
    // target and reproduce each file's recorded owner and mode (#552). For any other UID it
    // is inert and warns. Applied before the gate so the gate and the Job see the same
    // context.
    // Re-published on every pre-launch pass by design: the kube-runtime Recorder folds an
    // identical Event (same reason/note/regarding, within its TTL) into ONE object with a
    // climbing `series.count` (`io::event_ref` strips the churning resourceVersion so the
    // key matches), so this never mints a new Event per pass.
    let (resolved_mover, privileged_effect) = resolved_mover
        .with_privileged_mode_effect(privileged_mode, kopiur_api::common::MoverOperation::Restore);
    if let Some(msg) = privileged_effect.warning() {
        io::publish_warning_event(l.ctx, restore, "PrivilegedModeInert", "Reconcile", &msg).await;
    }
    resolved_mover
}

/// Privileged-mover gate (ADR §4.11/§G16, VolSync-parity): an elevated restore mover
/// (root/privileged/added caps/`privilegedMode`, container- OR pod-level) requires the
/// target namespace to opt in via the `kopiur.home-operations.com/privileged-movers`
/// annotation — a tenant there could otherwise reuse the minted mover SA at that
/// privilege. Refuse with a clear `MoverPermitted=False` condition + Event otherwise.
/// Mirrors the Snapshot gate.
///
/// A central mover pod runs in the operator namespace, so that namespace must
/// opt in as well: the workload namespace cannot consent on its behalf.
async fn refuse_unpermitted_privileged(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
    resolved_mover: &kopiur_api::common::ResolvedMover,
) -> Result<()> {
    let (ctx, restore, name) = (l.ctx, l.restore, l.name);
    let privileged_mode = restore.spec.mover.as_ref().and_then(|m| m.privileged_mode);
    let unpermitted = if kopiur_api::common::requires_privilege_resolved(
        Some(&resolved_mover.security_context),
        resolved_mover.pod_security_context.as_ref(),
        privileged_mode,
    ) {
        io::privileged_opt_in_missing(&ctx.client, l.namespace, l.mover_ns).await?
    } else {
        None
    };
    let Some(gate_ns) = unpermitted.as_deref() else {
        return Ok(());
    };
    let sa = ctx
        .mover_service_account
        .as_deref()
        .unwrap_or(config::DEFAULT_MOVER_NAME);
    let msg = privileged_refusal_message(restore, name, repo, gate_ns, sa);
    // LIVE base: the #464 heal wrote this same array moments ago and a
    // `conditions` patch REPLACES it, so the reconcile-start copy would
    // resurrect the hold and `doctor` would name it instead of this refusal.
    let existing = io::live_conditions(l.api, name, restore).await;
    park_pending_on_gate(
        l,
        &existing,
        &kopiur_api::gates::PRIVILEGED_MOVER_GATE,
        &msg,
    )
    .await?;
    io::publish_warning_event(
        ctx,
        restore,
        PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
        ALLOW_PRIVILEGED_MOVER_ACTION,
        &msg,
    )
    .await;
    // The fix is an out-of-band namespace annotation; the Namespace watch
    // (`watch::namespace_to_restores`) re-enqueues this Restore the moment
    // the opt-in lands, so the requeue is only a watch-desync backstop.
    Err(Error::BlockedOnGrant(msg))
}

/// **Pure.** The privileged-mover refusal text, naming the layer that actually
/// carries the elevation, not always the `Restore` — the gate runs on the
/// MERGED mover, and an elevation authored in the repository's `moverDefaults`
/// sent the operator to a `Restore` spec with nothing elevated in it (mirrors
/// the Snapshot gate, #464).
fn privileged_refusal_message(
    restore: &Restore,
    name: &str,
    repo: &ResolvedRepository,
    gate_ns: &str,
    sa: &str,
) -> String {
    let repo_ref = repo.repository_ref();
    let layer = io::attribute_elevation(
        // A Restore has no per-run layer above its own spec.
        false,
        restore
            .spec
            .mover
            .as_ref()
            .is_some_and(|m| m.requires_privilege()),
        io::mover_defaults_require_privilege(repo.mover_defaults.as_ref()),
    );
    let (carrier_kind, carrier_name, carrier_field) = match layer {
        io::ElevationLayer::Invocation | io::ElevationLayer::Recipe => {
            ("Restore", name, "spec.mover")
        }
        io::ElevationLayer::RepositoryDefaults => (
            repo_ref.kind.kind_str(),
            repo_ref.name.as_str(),
            "spec.moverDefaults",
        ),
        io::ElevationLayer::Composed => (
            "Restore",
            name,
            "spec.mover (including any securityContext it inherits from a workload)",
        ),
    };
    io::privileged_mover_message(carrier_kind, carrier_name, carrier_field, gate_ns, sa)
}

/// A restore that falls back to its explicit context is NOT tracking the workload it named —
/// report it, exactly as a backup does.
///
/// Called AFTER the privileged gate and the stale-`MoverPermitted` clear, for two reasons.
/// (1) After the privileged-mover gate: reporting before it emits a Warning Event about
/// fallback behavior for a run the gate then refuses, which never happens. (2) After the
/// "clear stale MoverPermitted" block: that block rebuilds `conditions` from the
/// reconcile-start copy, so a condition written before it is erased — and then re-written
/// and re-Evented on the next reconcile, forever.
///
/// Matched exhaustively (CLAUDE.md: "prefer an `enum` + exhaustive `match` over `if let` /
/// `_ =>` catch-alls in reconcile paths") so a new `InheritOutcome` variant cannot be
/// silently dropped here — the very failure mode this feature exists to remove.
async fn report_inherit_outcome(
    l: &Launch<'_>,
    outcome: &io::InheritOutcome,
    recorded_source: Option<&io::SnapshotRecordedSource>,
) {
    let (ctx, restore, namespace) = (l.ctx, l.restore, l.namespace);
    match outcome {
        io::InheritOutcome::Fallback { reason } => {
            report_restore_inherit_fallback(namespace, restore, reason, ctx).await;
        }
        // Recorded-identity inherit reports POSITIVELY too (unlike `workloadSelector`
        // restores, which stay Fallback-only): provable provenance is this mode's entire
        // value, so the condition must name the Snapshot, the recorded uid, and the
        // provenance — and a record that contributed nothing beyond the hardened
        // baseline must warn, not claim success.
        io::InheritOutcome::InheritedFromSnapshot { snapshot, uid, src } => {
            let meta = recorded_source.and_then(|s| s.meta.as_ref());
            let verdict = recorded_inherit_verdict(
                snapshot,
                *uid,
                *src,
                meta.and_then(|m| m.gid),
                meta.and_then(|m| m.fs_group),
            );
            report_restore_recorded_inherit(namespace, restore, &verdict, ctx).await;
        }
        // The backup-only `InheritPinnedNoUid` warning has no restore counterpart on purpose:
        // an fsGroup-only inherit is a *blessed* restore shape (`RestoreBasis::FsGroupMatch`),
        // because the target is a fresh read-write volume the kubelet does apply fsGroup to.
        // Warning there would flag a configuration the operator itself certifies as compatible.
        io::InheritOutcome::Inherited { .. } | io::InheritOutcome::NotRequested => {}
    }
}
