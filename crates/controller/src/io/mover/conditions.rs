//! The inherit-source-missing hold and the stale work-condition clearing: the
//! status conditions a missing inherit source parks on and heals from.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::{Api, ResourceExt};

use kopiur_api::common::InheritSecurityContextFrom;

use crate::error::Result;

/// How a **live-pod** `mover.inheritSecurityContextFrom` names its source, rendered for a
/// human: the label selector that was queried, or the source PVC whose consumer was hunted.
///
/// `None` for the modes this hold does not cover — the restore-only `snapshot` variant (whose
/// unresolvable case is the `MissingRecordedIdentity` hold, reported by the restore
/// reconciler) and a `pvcConsumer` on a run that has no source PVC at all (a spec error, not
/// an absent workload: telling that user to "scale the workload up" would be a wrong answer).
/// A `None` therefore means "leave this error exactly as it propagates today".
pub(crate) fn live_inherit_source_label(
    inherit: Option<&InheritSecurityContextFrom>,
    source_pvc: Option<&str>,
) -> Option<String> {
    // Exhaustive over the variants (the type-safety thesis): a new inherit mode must be
    // classified here deliberately rather than silently inheriting the `snapshot` arm's
    // leave-it-alone behavior.
    match inherit? {
        InheritSecurityContextFrom::WorkloadSelector(sel) => {
            let query = kopiur_api::expand::label_selector_string(&sel.pod_selector);
            Some(if query.is_empty() {
                "workloadSelector with an empty podSelector".to_string()
            } else {
                format!("workloadSelector `{query}`")
            })
        }
        InheritSecurityContextFrom::PvcConsumer(_) => {
            source_pvc.map(|claim| format!("pvcConsumer of source PVC `{claim}`"))
        }
        InheritSecurityContextFrom::Snapshot(_) => None,
    }
}

/// The condition/Event message for the `SecurityContextResolved=False` hold (#464): what
/// happened, why the run is HELD rather than proceeding, and how long it will wait.
///
/// `source` is [`live_inherit_source_label`]'s rendering, so the selector that matched
/// nothing is always named — the reporter's point in #464 was that a warning naming the
/// selector is worth more than any override.
///
/// **The REMEDIATION is `cause`'s job, not this wrapper's.** `cause` is the resolver's own
/// actionable sentence, and those sentences already name the levers that apply to the case
/// they diagnose — and they must keep doing so, because the same strings are the
/// `MissingDependency` text on the *fallback* path, where no wrapper runs. Restating them
/// here produced a ~1050-character message that said each lever twice, two of them nearly
/// verbatim, and offered "bring the workload back up" for an empty `podSelector`, where the
/// workload is fine. One owner: the cause. This wrapper contributes framing (what resolved
/// nothing, why that HOLDS rather than proceeding) and the park/re-check contract.
///
/// Pure and byte-stable: it rides a 300s requeue, so a volatile byte here would re-write
/// status on every pass, wake the primary watch and hot-loop the reconciler.
pub fn inherit_source_missing_message(source: &str, cause: &str) -> String {
    format!(
        "mover.inheritSecurityContextFrom ({source}) found nothing to inherit and no fallback \
         UID is set, so the run is held rather than run as the wrong UID. {} The run stays \
         `Pending`, re-checks every few minutes, and starts once this is fixed.",
        end_sentence(cause)
    )
}

/// `text` with a terminating `.` added when it does not already end in sentence punctuation.
///
/// The resolver causes are not uniform: two end in a full stop, but the empty-selector one
/// ends `(UID/GID match)` and the missing-container one ends in a backticked field name. Both
/// ran on into the next sentence of the composed hold message.
fn end_sentence(text: &str) -> String {
    let trimmed = text.trim_end();
    if trimmed.ends_with(['.', '!', '?', ':']) {
        trimmed.to_string()
    } else {
        format!("{trimmed}.")
    }
}

/// The `status.conditions` array of a SERIALIZED custom resource, as typed conditions.
///
/// The gate park below is generic over `Snapshot`/`Restore` (one writer, two reconcilers), and
/// neither `kube::Resource` nor any trait in this repo exposes `status.conditions` — so the
/// live object is read back through JSON. A single unparseable entry is DROPPED with a warning
/// rather than failing the whole extraction: returning an empty vec on one malformed condition
/// would make the upsert REPLACE (and so erase) every healthy condition beside it.
pub(crate) fn conditions_from_status(status: Option<&serde_json::Value>) -> Vec<Condition> {
    let Some(items) = status
        .and_then(|s| s.get("conditions"))
        .and_then(|c| c.as_array())
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(
            |item| match serde_json::from_value::<Condition>(item.clone()) {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "skipping an unparseable status condition");
                    None
                }
            },
        )
        .collect()
}

/// Park a `Snapshot`/`Restore` on the `SecurityContextResolved=False` hold (#464): write the
/// registered gate condition at `phase: Pending` and fire ONE Warning Event per transition.
///
/// Generic over the two work kinds on purpose — the hold is identical on both, and two
/// hand-written copies is exactly how a reason drifts on one side only.
///
/// Two properties are load-bearing, both learned the hard way elsewhere in this crate:
///
/// - the conditions array is built from a LIVE re-read ([`crate::io::live_conditions_source`]),
///   because a `conditions` merge patch REPLACES the array — a second writer in the same
///   reconcile that builds from the stale in-memory copy silently erases the first one's
///   condition;
/// - the Event fires only when [`crate::io::patch_status_if_changed`] reports a real write, so the
///   300s structural requeue cannot re-fire an identical Warning forever.
pub async fn park_on_inherit_source_missing<K>(
    api: &Api<K>,
    obj: &K,
    ctx: &crate::context::Context,
    message: &str,
) -> Result<()>
where
    K: kube::Resource<DynamicType = ()>
        + Clone
        + serde::Serialize
        + serde::de::DeserializeOwned
        + std::fmt::Debug,
{
    let name = obj.name_any();
    let Some(live) = crate::io::live_conditions_source(api, &name, obj).await else {
        return Ok(()); // deleted mid-reconcile
    };
    let status = serde_json::to_value(&live)
        .ok()
        .and_then(|v| v.get("status").cloned());
    let conditions = crate::io::upsert_gate(
        &conditions_from_status(status.as_ref()),
        &kopiur_api::gates::INHERIT_SOURCE_MISSING_GATE,
        message,
        obj.meta().generation,
    );
    if crate::io::patch_status_if_changed(
        api,
        &name,
        status.as_ref(),
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?
    {
        crate::io::publish_warning_event(
            ctx,
            obj,
            kopiur_api::consts::INHERIT_SOURCE_MISSING_REASON,
            crate::consts::SCALE_WORKLOAD_OR_PIN_MOVER_UID_ACTION,
            message,
        )
        .await;
    }
    Ok(())
}

/// How [`clear_work_condition_if_stale`] decides whether a clear is needed before
/// it pays for a live read. Exhaustive at every call site so the cost/soundness
/// trade-off is chosen explicitly, never by a defaulted bool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleCheck {
    /// Trust the reconcile-start (reflector-store) copy: no non-`True` entry there
    /// means no GET and no write. Sound ONLY where the store has demonstrably
    /// caught up with this controller's own earlier condition writes — the
    /// Job-exists observe paths, which run on a later pass than the pre-launch
    /// gate that wrote the block (and are re-polled every ~30s until terminal,
    /// so a still-lagging store is retried, not trusted forever).
    StoreCopy,
    /// Always re-read live. Required at the PRE-LAUNCH gate sites: the first
    /// post-unblock pass can run off a store copy older than the controller's own
    /// `<condition>=False` echo, and a skipped clear there was permanent — the
    /// mover Job then exists, the gate is never revisited, and the stale block
    /// rides the object to its terminal phase (#194). Costs one GET per
    /// pre-launch pass per condition, i.e. roughly once per backup/restore, since
    /// these sites stop running once the Job exists.
    Live,
}

/// Whether [`clear_work_condition_if_stale`] may return without a live read:
/// only under [`StaleCheck::StoreCopy`], and only when the store copy carries no
/// non-`True` `condition`. Pure, so the #194 decision is unit-tested directly.
pub(crate) fn may_skip_live_read(
    check: StaleCheck,
    store_conditions: &[Condition],
    condition: &str,
) -> bool {
    match check {
        StaleCheck::StoreCopy => !condition_is_not_true(store_conditions, condition),
        StaleCheck::Live => false,
    }
}

/// Clear a standing `<condition>=False` on a `Snapshot`/`Restore` whose blocker is
/// now gone — the shared shape behind the `MoverPermitted` and
/// `CredentialsAvailable` clears on both work kinds.
///
/// Two-stage on purpose, the [`crate::snapshot::clear_source_pvc_gate_if_parked`]
/// discipline:
/// 1. an optional cheap pre-check on the reconcile-start copy (see [`StaleCheck`]
///    for when that copy may be trusted), so runs that never tripped the gate pay
///    no live GET and write nothing at all; then
/// 2. a live re-read as the patch BASE and a re-check against it, because a
///    `conditions` patch REPLACES the array and this clear is never the first
///    conditions writer of its pass — the #464 inherit heal runs ahead of it, and
///    seeding from the start-of-pass copy would resurrect the hold onto a run that
///    has already resolved its securityContext. That resurrection is precisely what
///    made `kubectl kopiur doctor` name a scaled-up workload as the blocker while
///    the real one (a missing Secret) sat one slot later in the same array.
///
/// Either way a run whose LIVE array has no non-`True` `condition` writes nothing,
/// so the steady state stays a no-op. Returns without writing when the object
/// vanished mid-reconcile.
pub async fn clear_work_condition_if_stale<K>(
    api: &Api<K>,
    obj: &K,
    check: StaleCheck,
    condition: &str,
    reason: &str,
    message: &str,
) -> Result<()>
where
    K: kube::Resource<DynamicType = ()>
        + Clone
        + serde::Serialize
        + serde::de::DeserializeOwned
        + std::fmt::Debug,
{
    let stale = crate::io::conditions_from_status(
        serde_json::to_value(obj)
            .ok()
            .and_then(|v| v.get("status").cloned())
            .as_ref(),
    );
    if may_skip_live_read(check, &stale, condition) {
        return Ok(());
    }
    let name = obj.name_any();
    let Some(live) = crate::io::live_conditions_source(api, &name, obj).await else {
        return Ok(()); // deleted mid-reconcile
    };
    let existing = crate::io::conditions_from_status(
        serde_json::to_value(&live)
            .ok()
            .and_then(|v| v.get("status").cloned())
            .as_ref(),
    );
    if !condition_is_not_true(&existing, condition) {
        return Ok(());
    }
    let conditions = crate::io::upsert_condition(
        &existing,
        condition,
        true,
        reason,
        message,
        obj.meta().generation,
    );
    crate::io::patch_status(api, &name, serde_json::json!({ "conditions": conditions })).await?;
    Ok(())
}

/// Defense in depth for #194, called from the Job-EXISTS observe paths of both work
/// kinds: a mover Job existing proves the privileged-movers gate passed, so any
/// standing `MoverPermitted` that is not `True` is stale by construction — clear it.
///
/// [`StaleCheck::StoreCopy`] is sound here (the store has caught up with the
/// pre-launch pass's echo by now, and an in-flight Job is re-polled every ~30s), and it
/// keeps the steady state a true no-op: no GET, no write. Best-effort — a failed
/// clear must not abort the observation of the run's outcome; the next poll retries.
/// Must run AFTER any status write in the same pass that rebuilds `conditions` from
/// the reconcile-start copy, or that write would resurrect the block.
pub async fn clear_stale_mover_permitted_in_flight<K>(api: &Api<K>, obj: &K)
where
    K: kube::Resource<DynamicType = ()>
        + Clone
        + serde::Serialize
        + serde::de::DeserializeOwned
        + std::fmt::Debug,
{
    if let Err(e) = clear_work_condition_if_stale(
        api,
        obj,
        StaleCheck::StoreCopy,
        crate::consts::MOVER_PERMITTED_CONDITION,
        "Permitted",
        "the mover is permitted in this namespace",
    )
    .await
    {
        tracing::debug!(
            name = %obj.name_any(),
            error = %e,
            "could not clear stale MoverPermitted on an in-flight run; will retry"
        );
    }
}

/// Whether `conditions` carries `condition` at a non-`True` status — i.e. a stale
/// block worth clearing. Pure, so both stages of
/// [`clear_work_condition_if_stale`] agree by construction.
pub(crate) fn condition_is_not_true(conditions: &[Condition], condition: &str) -> bool {
    conditions
        .iter()
        .any(|c| c.type_ == condition && c.status != "True")
}

/// The conditions array that CLEARS a standing `SecurityContextResolved=False`, or `None` when
/// no hold is standing (so the caller writes nothing at all and the status stays byte-identical
/// to a run that was never held — the property that keeps this off the hot-loop).
///
/// Pure, so the guard is unit-tested directly. Same shape as
/// [`crate::snapshot::slot_heal_conditions`], which heals the pool gate for the same reason.
///
/// Healing is not cosmetic. `kubectl kopiur doctor` suppresses a stale gate only for a
/// TERMINAL phase, and the hold parks at `Pending` — so the very Snapshot that was held is the
/// one that later goes `Running`, and without this it would carry `SecurityContextResolved=
/// False` for the whole mover run (minutes on a small PVC, hours on a large first backup) while
/// `doctor` insisted it was "blocked … it will wait forever however new it is". That is the
/// exact inverse of the false diagnosis this condition was introduced to avoid, in the same
/// tool.
pub(crate) fn inherit_source_heal_conditions(
    existing: &[Condition],
    generation: Option<i64>,
) -> Option<Vec<Condition>> {
    let held = existing.iter().any(|c| {
        c.type_ == kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION && c.status != "True"
    });
    if !held {
        return None;
    }
    Some(crate::io::upsert_condition(
        existing,
        kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION,
        true,
        kopiur_api::consts::INHERIT_SOURCE_RESOLVED_REASON,
        "mover securityContext resolved",
        generation,
    ))
}

/// Clear a standing `SecurityContextResolved=False` on a `Snapshot`/`Restore` that has now
/// resolved its mover securityContext — the healing half of
/// [`park_on_inherit_source_missing`], which makes that row a BOTH-polarity gate writer.
///
/// Generic over the two work kinds, like the park. Reads the LIVE conditions rather than the
/// reconcile-start copy: the caller is never the first conditions writer of its reconcile
/// (the privileged-mover and credentials clears run around it), and a `conditions` patch
/// REPLACES the array.
///
/// Writes NOTHING when no hold is standing ([`inherit_source_heal_conditions`] returns `None`),
/// which is the overwhelmingly common case — so the heal costs one cached read and cannot churn
/// `resourceVersion` on a healthy run.
pub async fn heal_inherit_source_missing<K>(api: &Api<K>, obj: &K) -> Result<()>
where
    K: kube::Resource<DynamicType = ()>
        + Clone
        + serde::Serialize
        + serde::de::DeserializeOwned
        + std::fmt::Debug,
{
    let name = obj.name_any();
    let Some(live) = crate::io::live_conditions_source(api, &name, obj).await else {
        return Ok(()); // deleted mid-reconcile
    };
    let status = serde_json::to_value(&live)
        .ok()
        .and_then(|v| v.get("status").cloned());
    let Some(conditions) = inherit_source_heal_conditions(
        &conditions_from_status(status.as_ref()),
        obj.meta().generation,
    ) else {
        return Ok(());
    };
    crate::io::patch_status(api, &name, serde_json::json!({ "conditions": conditions })).await?;
    Ok(())
}
