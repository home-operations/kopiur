//! The mover securityContext assessments: the positive-only pre-launch
//! compatibility check, the inherit-outcome report, and the certain post-run
//! verdict from kopia's own output.

use k8s_openapi::api::core::v1::Pod;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::Snapshot;

use crate::consts::{
    INHERIT_APPLIED_REASON, INHERIT_FALLBACK_REASON, INHERIT_OVERRIDDEN_REASON,
    INHERIT_PINNED_NO_UID_REASON, MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION,
    PIN_WORKLOAD_RUN_AS_USER_ACTION, SECURITY_CONTEXT_COMPATIBLE_CONDITION,
    SECURITY_CONTEXT_COMPATIBLE_REASON, SECURITY_CONTEXT_INHERITED_CONDITION,
    SNAPSHOT_INCOMPLETE_REASON,
};
use crate::context::Context;
use crate::io;

use super::existing_conditions;

/// Best-effort, **positive-only** securityContext check for a backup source PVC. Lists the
/// workload pods mounting `claim` and, when the mover is *provably* compatible (root, or an
/// exact UID match with the workload), records `SecurityContextCompatible=True`. It NEVER
/// writes `False` or emits an Event: a securityContext-only heuristic can't see file modes, so
/// a UID mismatch is not proof of unreadability (world-readable data reads fine). The certain
/// `False`+Event comes only from [`assess_completed_backup`] (kopia's own output); the
/// advisory negative lives in the admission warning. Never returns an error.
/// `listed_pods` is an already-fetched **unfiltered** namespace pod list to reuse instead of
/// listing again (the `pvcConsumer` resolver's). It MUST be unfiltered: `workload_identities`
/// needs every pod mounting the claim, and a narrowed writer set can flip a mismatch to a false
/// `Compatible`. `None` → list here, as every other caller does.
#[allow(clippy::too_many_arguments)]
pub(super) async fn assess_backup_security_context(
    namespace: &str,
    backup: &Snapshot,
    claim: &str,
    source_read_only: bool,
    sc: &k8s_openapi::api::core::v1::SecurityContext,
    psc: Option<&k8s_openapi::api::core::v1::PodSecurityContext>,
    listed_pods: Option<&[Pod]>,
    ctx: &Context,
) {
    use kube::api::ListParams;

    let listed;
    let pods: &[Pod] = match listed_pods {
        Some(pods) => pods,
        None => {
            listed = match Api::<Pod>::namespaced(ctx.client.clone(), namespace)
                .list(&ListParams::default())
                .await
            {
                Ok(list) => list.items,
                // Best-effort: a transient list failure must never derail the backup.
                Err(e) => {
                    tracing::debug!(error = %e, %namespace, "securityContext compat: pod list failed; skipping");
                    return;
                }
            };
            &listed
        }
    };
    let mover = kopiur_api::secctx_compat::mover_identity(sc, psc);
    let identities = kopiur_api::secctx_compat::workload_identities(pods, claim);
    if let kopiur_api::secctx_compat::MoverReadCompat::Compatible { basis } =
        kopiur_api::secctx_compat::assess_read_compat(&mover, &identities, source_read_only)
    {
        // Name the basis and the actual UID: a bare "compatible" is what let the old
        // "by construction" claim hide the fact that nothing had been checked.
        let message = match basis {
            kopiur_api::secctx_compat::CompatBasis::RootMover => {
                "the mover runs as root (uid 0) with DAC_OVERRIDE (or equivalent), so it can read any file".to_string()
            }
            kopiur_api::secctx_compat::CompatBasis::ExactUidMatch => format!(
                "the mover's uid ({}) matches every workload writing to source PVC `{claim}`",
                mover
                    .uid
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| "?".into()),
            ),
        };
        let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
        set_security_context_compatible(&api, &backup.name_any(), backup, &message).await;
    }
    // Undecidable / likely-incompatible from securityContext alone → stay silent on the
    // reconcile path (no false alarms). The mover verifies it for real at runtime.
}

/// Report what `mover.inheritSecurityContextFrom` actually achieved, when it achieved
/// something other than plainly working. Warn-only — never blocks a run.
///
/// Each arm covers a way inheritance can quietly not do what the recipe implies:
///
/// - `Fallback` — no workload pod resolved; the explicit context stood in.
/// - `Inherited` but the workload pinned no identity — inheriting copied nothing usable and
///   the mover runs as its own image's UID. This is the misconfiguration behind the reported
///   `permission denied`-despite-`Compatible` bug.
/// - `Inherited` but an explicit `runAsUser` displaced it — correct by design (explicit wins),
///   but it makes inheritance a permanent no-op for that field, so it must not be silent.
///
/// **Backup-only.** A restore that inherits only an `fsGroup` is a *blessed* configuration
/// (`RestoreBasis::FsGroupMatch`) and maintenance has no source at all, so neither warrants an
/// "inheritance did nothing" warning.
pub(super) async fn report_inherit_outcome(
    namespace: &str,
    backup: &Snapshot,
    mover_security: &io::ResolvedMoverSecurity,
    resolved: &kopiur_api::common::ResolvedMover,
    explicit: Option<&kopiur_api::common::MoverSpec>,
    ctx: &Context,
) {
    let Some(verdict) = inherit_verdict(&mover_security.outcome, resolved, explicit) else {
        return; // no inheritance requested — the condition never applies
    };

    // Re-read the Snapshot rather than using the copy this reconcile started with.
    // `assess_backup_security_context` runs just before this in the pass and may have
    // already patched `SecurityContextCompatible` into status. A `conditions` patch REPLACES the whole array, so
    // computing it from the stale in-memory copy would silently erase that condition — two
    // writers in one reconcile, last one wins. (This is not hypothetical: it is what made the
    // e2e regression guard pass against a deliberately-reintroduced bug.)
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    let name = backup.name_any();
    let Some(live) = io::live_conditions_source(&api, &name, backup).await else {
        return; // deleted mid-reconcile
    };
    let existing = existing_conditions(&live);
    let conditions = io::upsert_condition(
        &existing,
        SECURITY_CONTEXT_INHERITED_CONDITION,
        verdict.ok,
        verdict.reason,
        &verdict.message,
        backup.meta().generation,
    );
    // Guard the Event behind an actual status transition. `publish_warning_event` has no dedup
    // of its own, and a Snapshot re-reconciles; without this the warning would re-fire on every
    // pass. `patch_status_if_changed` makes a repeat a true no-op.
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
                backup,
                verdict.reason,
                verdict.action,
                &verdict.message,
            )
            .await
        }
        Ok(_) => {}
        Err(e) => tracing::debug!(error = %e, "inherit outcome: condition patch failed"),
    }
}

/// The `SecurityContextInherited` verdict for one run. `None` ⇒ no inheritance was requested,
/// so the condition does not apply at all.
pub(super) struct InheritVerdict {
    /// Condition status: `true` when inheritance did what the recipe implies.
    pub(super) ok: bool,
    pub(super) reason: &'static str,
    pub(super) action: &'static str,
    pub(super) message: String,
}

/// Decide what `inheritSecurityContextFrom` actually achieved. Pure — no IO — so every arm is
/// unit-testable without a cluster.
///
/// **Every requested-inherit path yields a verdict, including the healthy one.** An
/// early-return on the happy path would make the condition write-once-and-stick: a user who
/// fixed their recipe would keep a stale `InheritOverridden` forever, because nothing would
/// ever flip it back. This is why `MoverPermitted` carries an explicit "clear the stale False"
/// block — modelling the healthy state as a real verdict removes the need for one.
pub(super) fn inherit_verdict(
    outcome: &io::InheritOutcome,
    resolved: &kopiur_api::common::ResolvedMover,
    explicit: Option<&kopiur_api::common::MoverSpec>,
) -> Option<InheritVerdict> {
    // What the mover ACTUALLY runs as, after every layer merged. `None` ⇒ no layer pinned a
    // UID, so it is the mover image's own.
    let effective = kopiur_api::common::effective_run_as_user(
        Some(&resolved.security_context),
        resolved.pod_security_context.as_ref(),
    );
    let identity = || match effective {
        Some(u) => format!("uid {u}"),
        None => format!(
            "its own image's uid {}",
            kopiur_api::common::MOVER_NONROOT_ID
        ),
    };

    match outcome {
        io::InheritOutcome::NotRequested => None,
        // Restore-only outcome (`inheritSecurityContextFrom.snapshot`): unreachable
        // from a backup — the variant is admission-rejected on SnapshotPolicy and the
        // backup reconciler passes no recorded source (the resolver errors before it
        // could ever produce this). Defensive: report no verdict rather than invent a
        // condition for a state that cannot arise here; the restore reconciler owns
        // the recorded-inherit reporting.
        io::InheritOutcome::InheritedFromSnapshot { snapshot, .. } => {
            tracing::debug!(
                %snapshot,
                "backup inherit_verdict saw the restore-only InheritedFromSnapshot outcome; \
                 ignoring (validators make this unreachable)"
            );
            None
        }
        io::InheritOutcome::Fallback { reason } => Some(InheritVerdict {
            ok: false,
            reason: INHERIT_FALLBACK_REASON,
            action: MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION,
            message: format!(
                "mover runs as {} from the explicit mover securityContext, so it is not tracking \
                 the workload: {reason}. Fix: scale the workload up or fix the selector, or drop \
                 inheritSecurityContextFrom if the explicit context is intended.",
                identity()
            ),
        }),
        // Inheriting copied nothing the mover would not have had anyway.
        io::InheritOutcome::Inherited {
            pod,
            container,
            pins_identity: false,
            ..
        } => Some(InheritVerdict {
            ok: false,
            reason: INHERIT_PINNED_NO_UID_REASON,
            action: PIN_WORKLOAD_RUN_AS_USER_ACTION,
            message: format!(
                "pod `{pod}`{} sets no runAsUser or groups, so there was nothing to inherit. The \
                 mover runs as {} and may get permission denied on the source. Fix: set \
                 runAsUser on the workload, or set mover.securityContext.runAsUser.",
                container
                    .as_deref()
                    .map(|c| format!(" (container `{c}`)"))
                    .unwrap_or_default(),
                identity(),
            ),
        }),
        io::InheritOutcome::Inherited {
            pod,
            uid: Some(inherited_uid),
            ..
        } if effective != Some(*inherited_uid) => {
            // Only the recipe's explicit context sits above the inherited layer, and the
            // pair merge resolves the effective identity to the HIGHEST layer that pins
            // one — so a displaced inherited uid always means the recipe pinned the
            // winner. (The old "the repository's moverDefaults overrides inherited
            // values" branch died with the cross-dimension shadowing bug: a lower layer
            // can no longer displace an inherited identity, in either dimension.)
            // Intended — explicit wins by design — but it makes inheritance a permanent
            // no-op for that field, and the compat condition is positive-only so it
            // stays silent on exactly this shape. Name the exact field so the remedy is
            // a one-line edit.
            debug_assert_eq!(
                kopiur_api::common::effective_run_as_user(
                    explicit.and_then(|m| m.security_context.as_ref()),
                    explicit.and_then(|m| m.pod_security_context.as_ref()),
                ),
                effective,
                "a displaced inherited uid can only come from the recipe's explicit context"
            );
            let field = if explicit
                .and_then(|m| m.security_context.as_ref())
                .and_then(|s| s.run_as_user)
                == effective
            {
                "mover.securityContext.runAsUser"
            } else {
                "mover.podSecurityContext.runAsUser"
            };
            Some(InheritVerdict {
                ok: false,
                reason: INHERIT_OVERRIDDEN_REASON,
                action: MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION,
                message: format!(
                    "mover runs as {}, not uid {inherited_uid} from pod `{pod}`, because this \
                     recipe's explicit {field} overrides it. Fix: Remove {field} to track the \
                     workload, or drop inheritSecurityContextFrom.",
                    identity()
                ),
            })
        }
        // Inheritance resolved and stuck: either the workload's UID survived every layer, or it
        // contributed groups (no UID) which is legitimate — the mover reads group-readable data
        // through the group bit. Reported positively so a stale warning from a previous
        // reconcile is cleared rather than left to rot.
        io::InheritOutcome::Inherited { pod, container, .. } => Some(InheritVerdict {
            ok: true,
            reason: INHERIT_APPLIED_REASON,
            action: MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION,
            message: format!(
                "the mover inherited its security context from pod `{pod}`{} and runs as {}",
                container
                    .as_deref()
                    .map(|c| format!(" (container `{c}`)"))
                    .unwrap_or_default(),
                identity(),
            ),
        }),
    }
}

/// Upsert `SecurityContextCompatible=True` on a Snapshot (idempotent, no Event — a positive
/// confirmation, never an alarm).
pub(super) async fn set_security_context_compatible(
    api: &Api<Snapshot>,
    name: &str,
    backup: &Snapshot,
    message: &str,
) {
    // Not the first conditions writer in this reconcile — the "clear any stale
    // MoverPermitted=False" block runs earlier in the pass and may have already
    // patched. Building `existing` from the reconcile-start copy would revert that clear, flipping MoverPermitted back to
    // False on a run that IS permitted. See `io::live_conditions_source`.
    let Some(live) = io::live_conditions_source(api, name, backup).await else {
        return; // deleted mid-reconcile
    };
    let existing = existing_conditions(&live);
    let conditions = io::upsert_condition(
        &existing,
        SECURITY_CONTEXT_COMPATIBLE_CONDITION,
        true,
        SECURITY_CONTEXT_COMPATIBLE_REASON,
        message,
        backup.meta().generation,
    );
    let current = serde_json::to_value(&backup.status).ok();
    if let Err(e) = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "conditions": conditions }),
    )
    .await
    {
        tracing::debug!(error = %e, %name, "securityContext compat: condition patch failed");
    }
}

/// Post-run check (warn-only): a COMPLETED backup whose mover recorded excluded entries
/// (`status.stats.filesFailed > 0`) is *incomplete* — kopia skipped unreadable source files
/// under an ignore-file-errors policy. This is the certain runtime signal (kopia's own
/// output), so it sets `SecurityContextCompatible=False` + a once-per-transition Warning
/// Event with the actionable fix. Never returns an error.
pub(super) async fn assess_completed_backup(
    ctx: &Context,
    api: &Api<Snapshot>,
    name: &str,
    backup: &Snapshot,
) {
    let failed = backup
        .status
        .as_ref()
        .and_then(|s| s.stats.as_ref())
        .and_then(|st| st.files_failed)
        .unwrap_or(0);
    if failed <= 0 {
        return;
    }
    let msg = format!(
        "backup completed but {failed} source entr{} could not be read and were skipped, so \
         the snapshot is incomplete (usually a UID/GID mismatch). Fix: match the mover to the \
         workload with mover.inheritSecurityContextFrom.pvcConsumer or runAsUser, or fix the \
         file permissions",
        if failed == 1 { "y" } else { "ies" },
    );
    let existing = existing_conditions(backup);
    let conditions = io::upsert_condition(
        &existing,
        SECURITY_CONTEXT_COMPATIBLE_CONDITION,
        false,
        SNAPSHOT_INCOMPLETE_REASON,
        &msg,
        backup.meta().generation,
    );
    let current = serde_json::to_value(&backup.status).ok();
    match io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "conditions": conditions }),
    )
    .await
    {
        Ok(true) => {
            io::publish_warning_event(
                ctx,
                backup,
                SNAPSHOT_INCOMPLETE_REASON,
                crate::consts::MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION,
                &msg,
            )
            .await;
        }
        Ok(false) => {}
        Err(e) => {
            tracing::debug!(error = %e, %name, "incomplete-backup condition patch failed");
        }
    }
}
