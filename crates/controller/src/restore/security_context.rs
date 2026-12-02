//! Reporting the restore mover's securityContext provenance (inherit fallback,
//! recorded-identity inherit) and the target-consumer compatibility assessment.

use super::*;

/// Park a populator `Restore` in `AwaitingClaim=True` / `Pending` with `reason`+`msg`
/// (no claiming PVC yet, or a WaitForFirstConsumer claim that hasn't been scheduled).
/// Report that this restore's `inheritSecurityContextFrom` could not resolve a workload pod and
/// its explicit `mover.securityContext` stood in. Warn-only — the run proceeds.
///
/// The restore peer of the backup's `report_inherit_outcome`. It carries only the `Fallback`
/// arm by design: `InheritPinnedNoUid` is backup-only (an fsGroup-only inherit is a blessed
/// restore shape), and `InheritOverridden` keys on reading the source, which a restore does not.
pub(super) async fn report_restore_inherit_fallback(
    namespace: &str,
    restore: &Restore,
    reason: &str,
    ctx: &Context,
) {
    let message = format!(
        "{reason}. Using the explicit mover.securityContext instead, so restored files are owned \
         as that context says."
    );
    // Not the first conditions writer in this reconcile — the privileged-mover gate and the
    // "clear stale MoverPermitted" block run above. Building `existing` from the
    // reconcile-start copy would let them erase this condition, which would then be re-written
    // and re-Evented on every subsequent reconcile. See `io::live_conditions_source`.
    let api: Api<Restore> = Api::namespaced(ctx.client.clone(), namespace);
    let name = restore.name_any();
    let Some(live) = io::live_conditions_source(&api, &name, restore).await else {
        return; // deleted mid-reconcile
    };
    let conditions = io::upsert_condition(
        &existing_conditions(&live),
        SECURITY_CONTEXT_INHERITED_CONDITION,
        false,
        INHERIT_FALLBACK_REASON,
        &message,
        restore.metadata.generation,
    );
    // Guard the Event behind a real transition: `publish_warning_event` has no dedup and a
    // Restore re-reconciles, so an unguarded write would re-fire the warning every pass.
    let current = serde_json::to_value(&live.status).ok();
    match io::patch_status_if_changed(
        &api,
        &name,
        current.as_ref(),
        serde_json::json!({ "conditions": conditions }),
    )
    .await
    {
        Ok(true) => {
            io::publish_warning_event(
                ctx,
                restore,
                INHERIT_FALLBACK_REASON,
                MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION,
                &message,
            )
            .await
        }
        Ok(false) => {}
        Err(e) => tracing::debug!(error = %e, "restore inherit fallback: condition patch failed"),
    }
}

/// Park the restore on the `MissingRecordedIdentity` hold:
/// `SecurityContextInherited=False` + `Pending` + a Warning Event (mirrors the
/// missing-ServiceAccount pattern above). The hold is permanent-*shaped* — a
/// pre-feature/foreign snapshot, or a catalog scan that has not materialized the
/// matching CR yet — so the caller requeues it on the slow structural cadence via
/// [`Error::MissingRecordedIdentity`], never the fast transient one.
pub(super) async fn report_missing_recorded_identity(
    restore: &Restore,
    api: &Api<Restore>,
    msg: &str,
    ctx: &Context,
) -> Result<()> {
    let name = restore.name_any();
    // Not necessarily the first conditions writer across reconciles — build from the
    // LIVE conditions and only patch (and Event) on a real transition, so the 300s
    // requeue does not re-fire an identical Warning forever.
    let Some(live) = io::live_conditions_source(api, &name, restore).await else {
        return Ok(()); // deleted mid-reconcile
    };
    let conditions = io::upsert_condition(
        &existing_conditions(&live),
        SECURITY_CONTEXT_INHERITED_CONDITION,
        false,
        MISSING_RECORDED_IDENTITY_REASON,
        msg,
        restore.metadata.generation,
    );
    let current = serde_json::to_value(&live.status).ok();
    if io::patch_status_if_changed(
        api,
        &name,
        current.as_ref(),
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?
    {
        io::publish_warning_event(
            ctx,
            restore,
            MISSING_RECORDED_IDENTITY_REASON,
            SET_EXPLICIT_MOVER_CONTEXT_ACTION,
            msg,
        )
        .await;
    }
    Ok(())
}

/// The `SecurityContextInherited` verdict for a restore that inherited the identity
/// RECORDED on its backup (`inheritSecurityContextFrom.snapshot`).
pub(super) struct RecordedInheritVerdict {
    /// `true` when the record contributed a real identity to reproduce.
    pub(super) ok: bool,
    pub(super) reason: &'static str,
    pub(super) message: String,
}

/// Decide what inheriting a backup's recorded identity actually achieved. Pure — every
/// arm is unit-testable without a cluster.
///
/// Reuses the pins-identity-vs-baseline logic from live-pod inherit: a record that
/// contributes nothing beyond the mover's own hardened baseline (no uid, no gid, and an
/// fsGroup that is absent or the hardened 65532) is a provable no-op — the mover runs
/// as its image's uid — and must warn (`RecordedPinnedNoUid`), not claim success. A
/// non-baseline fsGroup-only record is the blessed restore shape (the kubelet applies
/// fsGroup to the fresh target volume) and reports `True`, as does a pinned uid.
///
/// The message ALWAYS names the Snapshot, the recorded uid, and the provenance —
/// only `src: inherited` may claim the identity tracked the workload — and a recorded
/// ROOT uid is called out explicitly: recorded metadata is untrusted repository data
/// (anyone with repository write credentials can forge `{"schema":1,"uid":0}`), so the
/// elevation must stay auditable in the condition text even in namespaces already
/// annotated for privileged movers (plan §3.4).
pub(super) fn recorded_inherit_verdict(
    snapshot: &str,
    uid: Option<i64>,
    src: kopiur_api::recorded::RecordedSrc,
    gid: Option<i64>,
    fs_group: Option<i64>,
) -> RecordedInheritVerdict {
    use kopiur_api::common::MOVER_NONROOT_ID;
    use kopiur_api::recorded::RecordedSrc;

    // Exhaustive over the provenance so a new variant must state its honesty here.
    let provenance = match src {
        RecordedSrc::Inherited => {
            "provenance `inherited`: read from the live workload at backup time"
        }
        RecordedSrc::Explicit => {
            "provenance `explicit`: the backup mover's own context, never workload-derived"
        }
        RecordedSrc::Defaults => {
            "provenance `defaults`: mover defaults at backup time, not from the workload"
        }
        RecordedSrc::Unknown => "provenance is a value this kopiur version does not recognize",
    };

    let contributes =
        uid.is_some() || gid.is_some() || fs_group.is_some_and(|f| f != MOVER_NONROOT_ID);
    if !contributes {
        return RecordedInheritVerdict {
            ok: false,
            reason: RECORDED_PINNED_NO_UID_REASON,
            message: format!(
                "Snapshot `{snapshot}` recorded no uid, gid or fsGroup, so the mover runs as its \
                 default uid {MOVER_NONROOT_ID} ({provenance}). Fix: set \
                 mover.securityContext.runAsUser if the files need a specific owner."
            ),
        };
    }

    let identity = match uid {
        Some(u) => format!("uid {u}"),
        None => format!("default uid {MOVER_NONROOT_ID} with the recorded groups"),
    };
    let detail = [
        gid.map(|g| format!("gid {g}")),
        fs_group.map(|f| format!("fsGroup {f}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
    let detail = if detail.is_empty() {
        String::new()
    } else {
        format!(" ({detail})")
    };
    // A recorded ROOT uid must be visible in the condition itself: the privileged-mover
    // gate + Events fire elsewhere, but this text is what makes a FORGED uid-0 tag
    // auditable per-restore, naming both the elevation and where it came from.
    let root_note = if uid == Some(0) {
        format!(
            " The mover runs as root (uid 0) because Snapshot `{snapshot}` recorded uid 0. \
             Anyone with repository write access can forge this, so check the snapshot is \
             trusted. The namespace must also allow privileged movers."
        )
    } else {
        String::new()
    };
    RecordedInheritVerdict {
        ok: true,
        reason: RECORDED_APPLIED_REASON,
        message: format!(
            "the mover runs as {identity}{detail}, as recorded on Snapshot `{snapshot}` \
             ({provenance}).{root_note}"
        ),
    }
}

/// Write the recorded-inherit verdict as the `SecurityContextInherited` condition
/// (True or False) and, on a warning transition, a Warning Event. Mirrors
/// [`report_restore_inherit_fallback`]'s two-writer discipline: live conditions +
/// patch-if-changed, so the privileged-gate/stale-clear writers above are not erased
/// and a steady state re-fires nothing.
pub(super) async fn report_restore_recorded_inherit(
    namespace: &str,
    restore: &Restore,
    verdict: &RecordedInheritVerdict,
    ctx: &Context,
) {
    let api: Api<Restore> = Api::namespaced(ctx.client.clone(), namespace);
    let name = restore.name_any();
    let Some(live) = io::live_conditions_source(&api, &name, restore).await else {
        return; // deleted mid-reconcile
    };
    let conditions = io::upsert_condition(
        &existing_conditions(&live),
        SECURITY_CONTEXT_INHERITED_CONDITION,
        verdict.ok,
        verdict.reason,
        &verdict.message,
        restore.metadata.generation,
    );
    let current = serde_json::to_value(&live.status).ok();
    match io::patch_status_if_changed(
        &api,
        &name,
        current.as_ref(),
        serde_json::json!({ "conditions": conditions }),
    )
    .await
    {
        // Only a problem is worth an Event; the healthy arm is a silent confirmation.
        Ok(true) if !verdict.ok => {
            io::publish_warning_event(
                ctx,
                restore,
                verdict.reason,
                SET_EXPLICIT_MOVER_CONTEXT_ACTION,
                &verdict.message,
            )
            .await;
        }
        Ok(_) => {}
        Err(e) => {
            tracing::debug!(error = %e, "restore recorded inherit: condition patch failed");
        }
    }
}

/// Best-effort, **positive-only** restore-direction securityContext check. If a pod already
/// consumes the target PVC `claim` and the mover's *write* identity provably matches it (same
/// UID, or a matching `fsGroup` on the fresh volume), records
/// `RestoreSecurityContextCompatible=True`. It NEVER writes `False` or emits an Event: a
/// restore has no certain runtime signal (the future workload may not exist yet, and a
/// mismatch isn't proof the data will be unreadable), so a heuristic negative would be an
/// un-retractable false alarm. The advisory negative lives in the admission warning. Never
/// returns an error.
pub(super) async fn assess_restore_security_context(
    namespace: &str,
    restore: &Restore,
    claim: &str,
    sc: &k8s_openapi::api::core::v1::SecurityContext,
    psc: Option<&k8s_openapi::api::core::v1::PodSecurityContext>,
    ctx: &Context,
) {
    use k8s_openapi::api::core::v1::Pod;
    use kube::api::ListParams;

    let pods = match Api::<Pod>::namespaced(ctx.client.clone(), namespace)
        .list(&ListParams::default())
        .await
    {
        Ok(list) => list.items,
        Err(e) => {
            tracing::debug!(error = %e, %namespace, "restore securityContext compat: pod list failed; skipping");
            return;
        }
    };
    // The future consumer: a non-kopiur workload already mounting the target PVC (often none).
    let consumer = kopiur_api::secctx_compat::workload_identities(&pods, claim)
        .into_iter()
        .next();

    let mover = kopiur_api::secctx_compat::mover_write_identity(sc, psc);
    let kopiur_api::secctx_compat::RestoreWriteCompat::Compatible { .. } =
        kopiur_api::secctx_compat::assess_restore_compat(&mover, consumer.as_ref())
    else {
        // Absent consumer / undecidable / heuristic mismatch → stay silent (the admission
        // warning carries the advisory heads-up; there is no certain signal to assert here).
        return;
    };

    // Re-read rather than trust the copy this reconcile started with: an earlier step may have
    // already patched `SecurityContextInherited` (the InheritFallback report) into status, and a
    // `conditions` patch REPLACES the whole array — computing it from the stale copy would erase
    // that condition.
    let name = restore.name_any();
    let api: Api<Restore> = Api::namespaced(ctx.client.clone(), namespace);
    let Some(live) = io::live_conditions_source(&api, &name, restore).await else {
        return; // deleted mid-reconcile
    };
    let existing = live
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    let conditions = io::upsert_condition(
        &existing,
        RESTORE_SECURITY_CONTEXT_COMPATIBLE_CONDITION,
        true,
        SECURITY_CONTEXT_COMPATIBLE_REASON,
        "the workload using the target PVC can read what the mover writes (same UID or a \
         shared fsGroup)",
        restore.metadata.generation,
    );
    let current = serde_json::to_value(&live.status).ok();
    if let Err(e) = io::patch_status_if_changed(
        &api,
        &name,
        current.as_ref(),
        serde_json::json!({ "conditions": conditions }),
    )
    .await
    {
        tracing::debug!(error = %e, %name, "restore securityContext compat: condition patch failed");
    }
}
