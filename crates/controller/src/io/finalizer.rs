use super::*;

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, OwnerReference, Time};
use kube::api::{Patch, PatchParams};
use kube::core::ObjectMeta;
use kube::{Api, Resource, ResourceExt};
use serde::de::DeserializeOwned;

use crate::consts::API_VERSION;
use crate::error::{Error, Result};

/// Build an [`OwnerReference`] to a kopiur CR `obj` of the given `kind`.
/// `controller: true`, `blockOwnerDeletion: false` so children (Job/ConfigMap)
/// are reaped by GC with the CR but never block its deletion (§4.10).
pub fn owner_ref_for<K: Resource<DynamicType = ()>>(obj: &K, kind: &str) -> Result<OwnerReference> {
    let name = obj.meta().name.clone().ok_or_else(|| {
        Error::Invariant(format!("{kind} has no metadata.name for owner reference"))
    })?;
    let uid = obj.meta().uid.clone().ok_or_else(|| {
        Error::Invariant(format!("{kind} has no metadata.uid for owner reference"))
    })?;
    Ok(OwnerReference {
        api_version: API_VERSION.to_string(),
        kind: kind.to_string(),
        name,
        uid,
        controller: Some(true),
        block_owner_deletion: Some(false),
    })
}

/// Ensure `finalizer` is present on the object, patching it in if absent.
/// Returns `true` if a patch was issued (the caller should requeue rather than
/// proceed, so the next reconcile observes the finalizer).
pub async fn ensure_finalizer<K>(api: &Api<K>, obj: &K, finalizer: &str) -> Result<bool>
where
    K: Resource + DeserializeOwned + Clone + std::fmt::Debug,
{
    if obj.finalizers().iter().any(|f| f == finalizer) {
        return Ok(false);
    }
    let name = obj
        .meta()
        .name
        .clone()
        .ok_or_else(|| Error::Invariant("object has no name".into()))?;
    let mut finalizers = obj.finalizers().to_vec();
    finalizers.push(finalizer.to_string());
    let patch = serde_json::json!({ "metadata": { "finalizers": finalizers } });
    api.patch(
        &name,
        &PatchParams::apply(FIELD_MANAGER),
        &Patch::Merge(&patch),
    )
    .await?;
    Ok(true)
}

/// Remove `finalizer` from the object (the last finalizer cleared lets the API
/// server complete deletion). A no-op if it is already absent.
pub async fn remove_finalizer<K>(api: &Api<K>, obj: &K, finalizer: &str) -> Result<()>
where
    K: Resource + DeserializeOwned + Clone + std::fmt::Debug,
{
    if !obj.finalizers().iter().any(|f| f == finalizer) {
        return Ok(());
    }
    let name = obj
        .meta()
        .name
        .clone()
        .ok_or_else(|| Error::Invariant("object has no name".into()))?;
    let finalizers: Vec<String> = obj
        .finalizers()
        .iter()
        .filter(|f| *f != finalizer)
        .cloned()
        .collect();
    // A JSON-merge `null` would clear nothing extra; set the explicit array.
    let patch = serde_json::json!({ "metadata": { "finalizers": finalizers } });
    api.patch(
        &name,
        &PatchParams::apply(FIELD_MANAGER),
        &Patch::Merge(&patch),
    )
    .await?;
    Ok(())
}

/// Standard kopiur labels for a child object (origin/config/snapshot). ALWAYS
/// includes `app.kubernetes.io/managed-by=kopiur` (ADR-0005 §14(c)) so every
/// operator-created object is recognized as controller-owned by Argo/Flux (and so
/// is never pruned / reported `OutOfSync`). `extra` overlays additional labels.
pub fn child_labels(extra: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(
        crate::consts::MANAGED_BY_LABEL.to_string(),
        crate::consts::MANAGED_BY_VALUE.to_string(),
    );
    for (k, v) in extra {
        labels.insert(k.to_string(), v.to_string());
    }
    labels
}

/// Build a bare [`ObjectMeta`] with name+namespace+labels+owner (helper for
/// reconcilers creating child CRs like scheduled/discovered Snapshots).
pub fn child_meta(
    name: &str,
    namespace: &str,
    labels: BTreeMap<String, String>,
    owner: Option<OwnerReference>,
) -> ObjectMeta {
    ObjectMeta {
        name: Some(name.to_string()),
        namespace: Some(namespace.to_string()),
        labels: if labels.is_empty() {
            None
        } else {
            Some(labels)
        },
        owner_references: owner.map(|o| vec![o]),
        ..Default::default()
    }
}

/// The object to build a `conditions` array from: the LIVE one when it can be re-read, else
/// the caller's (possibly stale) copy. `None` means the object is **gone** — skip the write.
///
/// A `status.conditions` patch REPLACES the whole array, so a reconcile with two condition
/// writers must not build the second array from the object as it looked at the *start* — that
/// silently erases whatever the first writer just wrote. **Any writer that is not the first in
/// its reconcile must source `existing` through this.**
///
/// The three outcomes are deliberately distinct:
/// - live object → use it (the point).
/// - 404 → `None`. The object was deleted mid-reconcile; patching it would only 404 again and
///   any Event would name a gone object. Callers return.
/// - read error → the stale copy. Transient API trouble must not derail the run, and a
///   possibly-clobbered condition is the lesser harm.
pub async fn live_conditions_source<K>(api: &Api<K>, name: &str, fallback: &K) -> Option<K>
where
    K: Clone + serde::de::DeserializeOwned + std::fmt::Debug + Resource,
    K::DynamicType: Default,
{
    match api.get_opt(name).await {
        Ok(Some(live)) => Some(live),
        Ok(None) => None,
        Err(e) => {
            tracing::debug!(error = %e, %name, "conditions: re-read failed; using stale status");
            Some(fallback.clone())
        }
    }
}

/// The `status.conditions` array a writer that is NOT the first in its reconcile must build
/// on: the LIVE one, or the caller's (possibly stale) copy when the object is gone or
/// unreadable.
///
/// The thin `Vec<Condition>` face of [`live_conditions_source`], for the common shape where a
/// later writer needs only the ARRAY and must keep taking `observedGeneration` from the
/// object the reconcile actually observed — seeding both from a live re-read would stamp an
/// `observedGeneration` for a spec this pass never reconciled.
///
/// Returning the stale array on a gone/unreadable object is deliberate: it keeps such a
/// writer byte-identical to the unconditional `backup.status.conditions` it replaces, which
/// patched anyway and let the 404 surface as the reconcile's error.
pub async fn live_conditions<K>(api: &Api<K>, name: &str, fallback: &K) -> Vec<Condition>
where
    K: Clone + serde::Serialize + DeserializeOwned + std::fmt::Debug + Resource,
    K::DynamicType: Default,
{
    let obj = live_conditions_source(api, name, fallback)
        .await
        .unwrap_or_else(|| fallback.clone());
    super::conditions_from_status(
        serde_json::to_value(&obj)
            .ok()
            .and_then(|v| v.get("status").cloned())
            .as_ref(),
    )
}

/// Both halves a **second-in-pass gate write** needs from the LIVE object: the
/// `conditions` array to build on, and the `status` value to compare a
/// patch-if-changed body against.
///
/// A gate refusal does two things that must agree on ONE observation of the
/// object: it rebuilds `status.conditions` (a patch REPLACES the array, so a
/// stale base erases whatever an earlier writer in this same pass just wrote —
/// see [`live_conditions_source`]) and it decides, via
/// [`super::patch_status_if_changed`], whether the write is a real transition
/// worth an Event and a refusal metric. Sourcing the array from a live re-read
/// while comparing against the reconcile-start copy would report a spurious
/// transition on every pass, re-firing the Event forever — so the two come from
/// the same object here, or neither does.
///
/// On a gone/unreadable object this returns the caller's stale copy, matching
/// [`live_conditions`]: the subsequent patch then 404s and surfaces as the
/// reconcile's error, exactly as the unconditional `obj.status` it replaces did.
pub async fn live_conditions_and_status<K>(
    api: &Api<K>,
    name: &str,
    fallback: &K,
) -> (Vec<Condition>, Option<serde_json::Value>)
where
    K: Clone + serde::Serialize + DeserializeOwned + std::fmt::Debug + Resource,
    K::DynamicType: Default,
{
    let obj = live_conditions_source(api, name, fallback)
        .await
        .unwrap_or_else(|| fallback.clone());
    let status = serde_json::to_value(&obj)
        .ok()
        .and_then(|v| v.get("status").cloned());
    (super::conditions_from_status(status.as_ref()), status)
}

/// Upsert a status condition by `type_`, returning the full conditions vector to
/// patch. An existing condition of the same `type_` keeps its
/// `lastTransitionTime` while its `status` is unchanged (the timestamp marks the
/// last real transition, per the Kubernetes condition convention) and gets a
/// fresh one on a flip or first set. Other conditions are preserved unchanged.
///
/// ORDER-STABLE: an existing condition is replaced **in place**; only a new
/// `type_` appends. This is load-bearing, not cosmetic: a reconcile that
/// upserts two conditions in sequence (e.g. `Bootstrapped` then
/// `MaintenanceConfigured`) must produce a byte-identical array on the next
/// identical pass, so the status merge-patch is a server-side no-op. The old
/// filter-out-then-append shape moved the touched condition to the end each
/// call, so consecutive writes flipped the array order forever — every write
/// bumped `resourceVersion`, the primary watch re-queued the object, and the
/// controller hot-looped at reconcile speed (~30/s per repo, a pegged core).
pub fn upsert_condition(
    existing: &[Condition],
    type_: &str,
    status: bool,
    reason: &str,
    message: &str,
    observed_generation: Option<i64>,
) -> Vec<Condition> {
    let status_str = if status { "True" } else { "False" };
    upsert_condition_status(
        existing,
        type_,
        status_str,
        reason,
        message,
        observed_generation,
    )
}

/// Write a **structural gate** at its BLOCKED polarity, taking the condition
/// `type`, `reason` and polarity from the registry row itself
/// ([`kopiur_api::gates::STRUCTURAL_GATES`]) rather than restating them here.
///
/// The registry is the contract `kubectl kopiur doctor` reads (#359). A writer
/// that spells its own triple can drift from the row that describes it — one
/// renamed reason and the gate becomes invisible to the CLI while every test on
/// this side still passes. Sourcing both sides from one `const` removes that
/// class of drift for every gate whose write is unconditional and static; the
/// two rows whose writers upsert BOTH polarities from computed state
/// (`MassDeletionHeld`, `ScheduleRunnable`) keep their own `upsert_condition`
/// call and are covered by the `every_registered_gate_has_a_writer` test.
pub fn upsert_gate(
    existing: &[Condition],
    gate: &kopiur_api::gates::StructuralGate,
    message: &str,
    observed_generation: Option<i64>,
) -> Vec<Condition> {
    upsert_condition(
        existing,
        gate.condition,
        gate.blocked_is_true(),
        gate.reason,
        message,
        observed_generation,
    )
}

/// Tri-state [`upsert_condition`]: takes the condition `status` string directly so a
/// condition can be `"Unknown"` (the kstatus convention for "we can't tell yet"), not just
/// `"True"`/`"False"`. Same order-stable, transition-time-preserving semantics.
pub fn upsert_condition_status(
    existing: &[Condition],
    type_: &str,
    status_str: &str,
    reason: &str,
    message: &str,
    observed_generation: Option<i64>,
) -> Vec<Condition> {
    let prior = existing.iter().find(|c| c.type_ == type_);
    let last_transition_time = match prior {
        Some(c) if c.status == status_str => c.last_transition_time.clone(),
        _ => Time(k8s_openapi::jiff::Timestamp::now()),
    };
    let updated = Condition {
        type_: type_.to_string(),
        status: status_str.to_string(),
        reason: reason.to_string(),
        message: message.to_string(),
        last_transition_time,
        observed_generation,
    };
    let mut out: Vec<Condition> = existing.to_vec();
    match out.iter_mut().find(|c| c.type_ == type_) {
        Some(slot) => *slot = updated,
        None => out.push(updated),
    }
    out
}

/// The kstatus outcome a reconcile reports via [`set_ready`] (ADR-0005 §2).
/// Closed enum so the Ready/Reconciling/Stalled mapping is exhaustive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyOutcome {
    /// The resource reached its desired state: `Ready=True`, `Reconciling=False`,
    /// `Stalled=False`.
    Ready,
    /// A reconcile is in progress (not yet Ready, but not stuck): `Ready=False`,
    /// `Reconciling=True`, `Stalled=False`.
    Reconciling,
    /// The resource cannot make progress by just waiting: `Ready=False`,
    /// `Reconciling=False`, `Stalled=True`. Usually a terminal error that needs
    /// a spec change (mapped from `ErrorClass::Terminal`), but some `Stalled`
    /// reasons describe a failed RUN and clear by themselves on the next
    /// success — `LastRunFailed`, `ReplicationFailed`, `TriggeredRunFailed`
    /// (the last on a new token, or its removal). `Stalled` means "will not
    /// resolve by waiting alone", not "permanent".
    Stalled,
}

/// Upsert the standard kstatus conditions (`Ready`, `Reconciling`, `Stalled`) for
/// `outcome` onto `existing`, preserving each condition's transition time when its
/// status is unchanged and flipping it on a real change (delegating to
/// [`upsert_condition`]). This is what makes `kubectl wait --for=condition=Ready`
/// and Flux/Argo health checks work against every kopiur CRD (ADR-0005 §2). The
/// `observedGeneration` is stamped on each condition. `reason`/`message` describe
/// the current state for humans (and machine-readable `reason`).
///
/// Every reconciled CRD calls this at the end of a reconcile with the outcome
/// derived from its phase (where one exists) or its domain conditions.
pub fn set_ready(
    existing: &[Condition],
    generation: Option<i64>,
    outcome: ReadyOutcome,
    reason: &str,
    message: &str,
) -> Vec<Condition> {
    let (ready, reconciling, stalled) = match outcome {
        ReadyOutcome::Ready => (true, false, false),
        ReadyOutcome::Reconciling => (false, true, false),
        ReadyOutcome::Stalled => (false, false, true),
    };
    use crate::consts::{READY_CONDITION, RECONCILING_CONDITION, STALLED_CONDITION};
    // Reason strings for the non-headline conditions are derived from the outcome so
    // they're always non-empty (the Condition contract requires a reason).
    let conds = upsert_condition(
        existing,
        READY_CONDITION,
        ready,
        reason,
        message,
        generation,
    );
    let conds = upsert_condition(
        &conds,
        RECONCILING_CONDITION,
        reconciling,
        if reconciling { reason } else { "Settled" },
        message,
        generation,
    );
    // A standing child rejection (#887) is not this writer's to clear: the
    // reconciler writes `Ready`/`Reconciling` BEFORE the apply that is being
    // rejected, so clearing it here would flip `Stalled` False then True on
    // every pass, and each flip is a watch event that starts the next pass.
    // It stays until a pass gets through ([`super::surface_child_rejection`])
    // or a terminal verdict replaces it.
    if !stalled && conds.iter().any(super::is_child_rejection) {
        return conds;
    }
    upsert_condition(
        &conds,
        STALLED_CONDITION,
        stalled,
        if stalled { reason } else { "NotStalled" },
        message,
        generation,
    )
}

/// The transition guard every "patch Ready only when it changes" writer shares:
/// whether `existing` already carries the `Ready` condition [`set_ready`] would
/// write for `(outcome, reason)` — same status AND same reason. A missing `Ready`
/// condition is a change. Exhaustive over [`ReadyOutcome`] (no `_ => "False"`
/// catch-all) so a fourth outcome must state its `Ready` status here.
pub fn ready_unchanged(existing: &[Condition], outcome: ReadyOutcome, reason: &str) -> bool {
    let target = match outcome {
        ReadyOutcome::Ready => "True",
        ReadyOutcome::Reconciling | ReadyOutcome::Stalled => "False",
    };
    existing
        .iter()
        .find(|c| c.type_ == crate::consts::READY_CONDITION)
        .is_some_and(|c| c.status == target && c.reason == reason)
}

/// The FULL no-op guard: whether `existing` already carries every condition
/// [`set_ready`] would write for `(generation, outcome, reason)` — `Ready`,
/// `Reconciling` and `Stalled`, each with the status, reason and
/// `observedGeneration` `set_ready` produces. Messages are not compared (a
/// writer may deliberately keep another writer's message, e.g. the mover's
/// kopia error). Stricter than [`ready_unchanged`]: a mover that merge-patched
/// `conditions: [Ready]` (replacing the array) leaves `Ready` matching but the
/// companions gone, and this guard reports that as a change (#871).
pub fn ready_set_current(
    existing: &[Condition],
    generation: Option<i64>,
    outcome: ReadyOutcome,
    reason: &str,
) -> bool {
    use crate::consts::{READY_CONDITION, RECONCILING_CONDITION, STALLED_CONDITION};
    let (ready, reconciling, stalled) = match outcome {
        ReadyOutcome::Ready => (true, false, false),
        ReadyOutcome::Reconciling => (false, true, false),
        ReadyOutcome::Stalled => (false, false, true),
    };
    let wanted = [
        (READY_CONDITION, ready, reason),
        (
            RECONCILING_CONDITION,
            reconciling,
            if reconciling { reason } else { "Settled" },
        ),
        (
            STALLED_CONDITION,
            stalled,
            if stalled { reason } else { "NotStalled" },
        ),
    ];
    wanted.iter().all(|(type_, on, why)| {
        let status = if *on { "True" } else { "False" };
        existing
            .iter()
            .find(|c| c.type_ == *type_)
            .is_some_and(|c| {
                // A standing child rejection is what `set_ready` leaves in
                // place for a non-stalled outcome, so it counts as current.
                (!stalled && super::is_child_rejection(c))
                    || (c.status == status
                        && c.reason == *why
                        && c.observed_generation == generation)
            })
    })
}

/// Map a [`RepositoryPhase`](kopiur_api::RepositoryPhase) to its kstatus
/// [`ReadyOutcome`] (issue #245). `Repository`/`ClusterRepository` must call
/// [`set_ready`] with this on EVERY terminal status write — not just the suspend
/// branch — or the standard `Ready`/`Reconciling`/`Stalled` conditions freeze at
/// whatever generation last wrote them (e.g. a `Suspended` reason that survives a
/// resume), which hangs Flux `wait: true` health checks.
///
/// - `Ready` → `Ready` (the repository is connected and healthy).
/// - `Degraded`/`Initializing`/`Pending` → `Reconciling` (reachable-but-not-yet-
///   settled, or a retryable failure the operator keeps retrying): `Ready=False`
///   with `Reconciling=True`, so a health check waits rather than passing prematurely.
/// - `Failed` → `Stalled` (a terminal connect/create failure): `Ready=False` with
///   `Stalled=True`, so a health check fails fast instead of hanging until timeout.
pub fn ready_outcome_for_phase(phase: &kopiur_api::RepositoryPhase) -> ReadyOutcome {
    use kopiur_api::RepositoryPhase;
    match phase {
        RepositoryPhase::Ready => ReadyOutcome::Ready,
        RepositoryPhase::Pending | RepositoryPhase::Initializing | RepositoryPhase::Degraded => {
            ReadyOutcome::Reconciling
        }
        RepositoryPhase::Failed => ReadyOutcome::Stalled,
        // Never `Ready` and never `Stalled`: an uninterpretable phase must not
        // let a Flux `wait: true` health check pass, nor fail it fast on a
        // repository that may well be mid-bootstrap under a newer operator.
        // `Reconciling` keeps the check waiting — the honest answer.
        RepositoryPhase::Unknown(_) => ReadyOutcome::Reconciling,
    }
}
