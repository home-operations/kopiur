//! Referent resolution for a schedule: its target policies (a single
//! `policyRef`, or each `policySelector` match), and the effective cron timing
//! inherited from their repositories' `scheduleDefaults` — `Degraded`, never a
//! fake UTC, when a referent cannot be read.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono_tz::Tz;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use kopiur_api::common::{
    PolicyRef, ScheduleDefaults, ScheduleJitterResolution, TimezoneAmbiguity, effective_timezone,
    resolve_schedule_jitter, resolve_tz,
};
use kopiur_api::{SnapshotPolicy, SnapshotSchedule};

use super::policy_matches_selector;
use super::timing::ScheduleResolution;
#[cfg(doc)]
use super::timing::resolve_pinned_slot;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// Resolve the set of `SnapshotPolicy` targets a fire should create a `Snapshot`
/// for (ADR-0005 §10). With `policyRef` it's the single named policy. With
/// `policySelector` it lists `SnapshotPolicy`s in the schedule's namespace and
/// returns each matching the selector (skipping suspended policies — §14(e)). The
/// XOR is webhook-enforced and re-validated in `reconcile_inner`; here a schedule
/// with neither yields an empty set (no fire).
pub(super) async fn target_policy_refs(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
) -> Result<Vec<PolicyRef>> {
    if let Some(pref) = &schedule.spec.policy_ref {
        return Ok(vec![pref.clone()]);
    }
    let Some(selector) = &schedule.spec.policy_selector else {
        return Ok(Vec::new());
    };
    // Fan-out: read SnapshotPolicies in the schedule's namespace and filter by the
    // selector. (The schedule fires policies in its own namespace; a policyRef may
    // still cross namespaces, but the selector form is namespace-local by design.)
    // Prefer the shared SnapshotPolicy reflector store when published AND synced
    // (#382 M2) — this runs twice per reconcile (timezone default + fire loop),
    // so serving it in-process removes two LISTs. A cold store falls back to the
    // live LIST: an unset/unsynced store read as "no targets" would silently
    // skip firing (design rule R2 — live fallback, never deferral-as-empty).
    if let Some(store) = ctx.synced_config_store() {
        let state = store.state();
        return Ok(select_policy_targets(
            state.iter().map(Arc::as_ref),
            namespace,
            selector,
        ));
    }
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), namespace);
    let policies = api.list(&ListParams::default()).await?.items;
    Ok(select_policy_targets(policies.iter(), namespace, selector))
}

/// **Pure.** The `policySelector` fan-out target set: every policy **in
/// `namespace`** matching `selector`, skipping suspended policies (§14(e)),
/// sorted by name (parity with the apiserver's name-ordered LIST, so the fire
/// loop's per-policy child naming is order-stable however the set was read).
///
/// The namespace filter is INSIDE this kernel deliberately (audit C4): the
/// reflector store is install-scope-wide, so an in-process replacement for a
/// namespaced label-selector LIST must filter namespace AND label — a
/// label-only filter would merge a matching policy from ANOTHER namespace into
/// this schedule's fan-out.
pub(super) fn select_policy_targets<'a>(
    policies: impl IntoIterator<Item = &'a SnapshotPolicy>,
    namespace: &str,
    selector: &k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector,
) -> Vec<PolicyRef> {
    let mut refs: Vec<PolicyRef> = policies
        .into_iter()
        .filter(|p| {
            p.metadata.namespace.as_deref() == Some(namespace)
                && !p.spec.suspend
                && policy_matches_selector(
                    p.metadata.labels.as_ref().unwrap_or(&BTreeMap::new()),
                    selector,
                )
        })
        .map(|p| PolicyRef {
            name: p.name_any(),
            namespace: None,
        })
        .collect();
    refs.sort_by(|a, b| a.name.cmp(&b.name));
    refs
}

/// Resolve the effective cron timing inputs for this reconcile — the timezone (see
/// [`effective_timezone`]) AND the deterministic jitter window (see
/// [`resolve_schedule_jitter`]).
///
/// Each half is independent: `spec.schedule.timezone` / `spec.schedule.jitter` wins
/// for its own half with no inheritance. Lookups are skipped entirely only when BOTH
/// are set — an explicit timezone alone can't answer where the jitter window comes
/// from. Otherwise it GETs each target policy and resolves that policy's
/// repositories' `scheduleDefaults`, then applies agree-or-UTC to the timezones and
/// agree-or-no-jitter to the windows.
///
/// A jitter disagreement is warn-logged here rather than surfaced as a condition
/// (deliberately asymmetric with timezone): "no jitter" is a benign, correct
/// schedule, whereas the wrong timezone silently moves backups by hours.
///
/// Returns [`ScheduleResolution::Degraded`] on any referent GET/list failure (or a
/// missing policy/repo) rather than a genuinely-resolved UTC/no-jitter: a missing or
/// unreadable referent must not wedge scheduling, and — critically — must not be
/// mistaken for real values and used to invalidate an established pin (see
/// [`resolve_pinned_slot`]). The pin's own requeue plus the referent watch recover
/// once the referent returns.
///
/// Note an *empty* matched-policy set (a selector that matches nothing) is a genuine
/// `Resolved { tz: UTC, jitter: None }`, not `Degraded` — there was nothing to
/// inherit, and pinning that is correct.
pub(super) async fn resolve_effective_schedule(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
) -> ScheduleResolution {
    let own_tz = schedule.spec.schedule.timezone.as_deref();
    let own_jitter = schedule.spec.schedule.jitter.as_deref();
    // Both halves set explicitly ⇒ nothing to inherit, so skip the referent lookup.
    if let (Some(tz), Some(jitter)) = (own_tz, own_jitter) {
        return ScheduleResolution::Resolved {
            tz: resolve_tz(Some(tz)),
            ambiguity: None,
            jitter: Some(jitter.to_string()),
        };
    }
    let Some(defaults) = matched_repo_schedule_defaults(ctx, schedule, namespace).await else {
        // Only the INHERITED halves are unknown: an explicitly-set timezone or
        // jitter needed no lookup, so it rides through the degrade rather than
        // collapsing to UTC / un-jittered.
        return ScheduleResolution::Degraded {
            own_tz: own_tz.map(|t| resolve_tz(Some(t))),
            own_jitter: own_jitter.map(str::to_string),
        };
    };
    let (tz, ambiguity) = inherited_timezone(own_tz, &defaults);
    // Exhaustive: a disagreement is a decision (apply no jitter AND tell the
    // operator), not the same fact as "everyone agreed on no jitter".
    let jitter = match inherited_jitter(own_jitter, &defaults) {
        ScheduleJitterResolution::Agreed(window) => window,
        ScheduleJitterResolution::Disagreed { candidates } => {
            tracing::warn!(
                schedule = %schedule.name_any(),
                namespace = %namespace,
                candidates = %candidates.join(", "),
                "matched repositories disagree on scheduleDefaults.jitter; using no jitter. \
                 Fix: set spec.schedule.jitter"
            );
            None
        }
    };
    ScheduleResolution::Resolved {
        tz,
        ambiguity,
        jitter,
    }
}

/// Gather one [`ScheduleDefaults`] per repository of every matched target policy
/// (the same target set the fire path uses — a single `policyRef`, or each
/// `policySelector` match). One entry PER REPOSITORY (#368): a multi-repo policy's
/// members feed the same agree-or-UTC / agree-or-no-jitter kernels as cross-policy
/// defaults do, so within-policy disagreement resolves identically.
///
/// `None` means the pass is **degraded** — a referent GET/list failed, or a matched
/// policy/repository was missing. The reason is logged here because the caller only
/// needs the yes/no: it maps `None` straight onto [`ScheduleResolution::Degraded`],
/// which preserves an established pin rather than mistaking a failure for a genuine
/// "UTC, no jitter" resolution.
async fn matched_repo_schedule_defaults(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
) -> Option<Vec<ScheduleDefaults>> {
    let policy_refs = match target_policy_refs(ctx, schedule, namespace).await {
        Ok(refs) => refs,
        Err(e) => {
            tracing::debug!(error = %e, "listing target policies for schedule defaults failed; degrading (established pin preserved)");
            return None;
        }
    };
    let mut defaults: Vec<ScheduleDefaults> = Vec::with_capacity(policy_refs.len());
    for pref in &policy_refs {
        match policy_repo_schedule_defaults(ctx, pref, namespace).await {
            Ok(per_repo) => defaults.extend(per_repo),
            Err(e) => {
                tracing::debug!(policy = %pref.name, error = %e, "resolving policy repository schedule defaults failed; degrading (established pin preserved)");
                return None;
            }
        }
    }
    Some(defaults)
}

/// **Pure.** Project the matched repositories' `scheduleDefaults` onto the timezone
/// half and run the agree-or-UTC kernel. An explicit `spec.schedule.timezone` (`own`)
/// wins outright and is never ambiguous — the lookups happened only because the
/// jitter half still needed them.
pub(super) fn inherited_timezone(
    own: Option<&str>,
    defaults: &[ScheduleDefaults],
) -> (Tz, Option<TimezoneAmbiguity>) {
    if let Some(own) = own {
        return (resolve_tz(Some(own)), None);
    }
    let zones: Vec<Option<String>> = defaults.iter().map(|d| d.timezone.clone()).collect();
    effective_timezone(None, &zones)
}

/// **Pure.** The jitter half of [`inherited_timezone`]: project the matched
/// repositories' `scheduleDefaults` onto the jitter window and run the
/// agree-or-no-jitter kernel, preserving the disagreement signal for the caller's
/// warn (see [`ScheduleJitterResolution`]).
pub(super) fn inherited_jitter(
    own: Option<&str>,
    defaults: &[ScheduleDefaults],
) -> ScheduleJitterResolution {
    if let Some(own) = own {
        return ScheduleJitterResolution::Agreed(Some(own.to_string()));
    }
    let windows: Vec<Option<String>> = defaults.iter().map(|d| d.jitter.clone()).collect();
    resolve_schedule_jitter(None, &windows)
}

/// GET one target policy and return its repository/-ies' `scheduleDefaults`, one
/// entry PER REPOSITORY (#368 audit M9: a multi-repo policy contributes each
/// member's defaults, so the entries flow through the SAME agree-or-UTC + ambiguity
/// kernel ([`effective_timezone`]) — and the same agree-or-no-jitter kernel
/// ([`resolve_schedule_jitter`]) — as cross-policy defaults do; all members agree ⇒
/// that value; disagreement ⇒ UTC + the existing `TimezoneDefaultAmbiguous` warning
/// condition (timezone) or no jitter + a warn log (jitter), deterministically, with
/// no new admission machinery). The single-repo shape returns exactly one entry —
/// behavior unchanged. Honors `policyRef.namespace` for a cross-namespace ref; the
/// policy's repositories resolve in the policy's own namespace (matching how the
/// policy itself resolves them). A repository that sets no `scheduleDefaults` at all
/// contributes the empty default (every field `None`), which is exactly "sets no
/// default" for each half.
async fn policy_repo_schedule_defaults(
    ctx: &Context,
    policy_ref: &PolicyRef,
    schedule_ns: &str,
) -> Result<Vec<ScheduleDefaults>> {
    let policy_ns = policy_ref.namespace.as_deref().unwrap_or(schedule_ns);
    // Store-backed point reads (#382 M2): policy + repository both come from
    // the fetch kernel — a miss/cold store is live-confirmed, so the error
    // shapes (and the caller's Degraded handling) are unchanged.
    let policy = io::fetch_policy(ctx, policy_ns, &policy_ref.name)
        .await?
        .ok_or_else(|| {
            Error::MissingDependency(format!("SnapshotPolicy {policy_ns}/{}", policy_ref.name))
        })?;
    let mut defaults = Vec::new();
    for rref in kopiur_api::repository_refs(&policy.spec) {
        let repo = io::resolve_repository_ref_cached(ctx, rref, policy_ns).await?;
        defaults.push(repo.schedule_defaults.unwrap_or_default());
    }
    Ok(defaults)
}
