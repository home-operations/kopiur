//! Status projection for the live-policy pass: the Ready / `RepositoriesReady`
//! conditions, the warn-only `ScratchStorageClassIgnored` and
//! `UnsupportedKopiaArgs` conditions (with their flip-to-True Warning Events),
//! and the final guarded status body.

use kopiur_api::SnapshotPolicy;
use kopiur_api::common::{PolicyReadinessSpec, RepositoryRef};

use super::readiness::{PolicyRepoTarget, repository_summary_string};
use super::reconcile::PolicyPass;
use super::run_outcome::PolicyRunFold;
use super::verify_fold::VerifyFold;
use crate::context::Context;
use crate::error::Result;
use crate::io;
use crate::run_outcome::{RunHealth, TriggerGate, fold_readiness, last_run_condition};

/// This pass's run-outcome readiness inputs (#871): the effective
/// `spec.readiness`, the per-cell fold reduced to [`RunHealth`], and the
/// `spec.trigger.manual` gate. Bundled so the trigger state enters
/// [`policy_ready_conditions`] in exactly one place.
pub(super) struct PolicyRunReadiness<'a> {
    pub(super) readiness: PolicyReadinessSpec,
    pub(super) health: &'a RunHealth,
    pub(super) trigger: &'a TriggerGate,
}

/// **Pure.** The kstatus conditions for the final policy status write: Ready
/// when every repository is, Reconciling (reason `RepositoryNotReady`) plus the
/// BLOCKED `RepositoriesReady` gate otherwise. On the all-ready side the gate
/// is cleared to `True` only when the condition already exists — a policy that
/// was never gated never grows the condition, keeping the healthy single-repo
/// status wire byte-identical.
///
/// #871: `LastRunSucceeded` is written on both arms (both polarities, from
/// `run.health`). Only the all-ready arm consults [`fold_readiness`], so a
/// repository hold keeps its precedence; under the default `Reconciled` mode
/// the fold is `None` and `Ready` is exactly what it was before.
pub(super) fn policy_ready_conditions(
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    generation: Option<i64>,
    all_ready: bool,
    held_reason: &str,
    gate_message: &str,
    run: &PolicyRunReadiness<'_>,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    let conditions = if all_ready {
        let override_ = fold_readiness(
            run.readiness.mode,
            run.readiness.failure_threshold,
            run.health,
            run.trigger,
        );
        let conditions = match &override_ {
            Some(o) => io::set_ready(existing, generation, o.outcome, o.reason, &o.message),
            None => io::set_ready(
                existing,
                generation,
                io::ReadyOutcome::Ready,
                "Reconciled",
                "SnapshotPolicy reconciled; retention enforced",
            ),
        };
        if existing
            .iter()
            .any(|c| c.type_ == crate::consts::REPOSITORIES_READY_CONDITION)
        {
            io::upsert_condition(
                &conditions,
                crate::consts::REPOSITORIES_READY_CONDITION,
                true,
                "AllRepositoriesReady",
                "every referenced repository is Ready",
                generation,
            )
        } else {
            conditions
        }
    } else {
        let conditions = io::set_ready(
            existing,
            generation,
            io::ReadyOutcome::Reconciling,
            held_reason,
            gate_message,
        );
        io::upsert_gate(
            &conditions,
            &kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE,
            gate_message,
            generation,
        )
    };
    last_run_condition(&conditions, generation, run.health)
}

/// **Pure.** The `UnsupportedKopiaArgs` state for a policy (#708): `Some((true,
/// message))` when its legacy `spec.extraArgs` carries refused kopia flags,
/// `Some((false, …))` to clear a condition that is present, `None` when there is
/// nothing to say (no findings and never flagged) — so a healthy policy's status
/// never grows the condition.
pub(super) fn kopia_args_state(
    spec: &kopiur_api::SnapshotPolicySpec,
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<(bool, String)> {
    let findings = kopiur_api::validate::legacy_extra_args_findings(spec);
    if findings.is_empty() {
        return existing
            .iter()
            .any(|c| c.type_ == crate::consts::UNSUPPORTED_KOPIA_ARGS_CONDITION)
            .then(|| {
                (
                    false,
                    "spec.extraArgs carries no refused kopia flag".to_string(),
                )
            });
    }
    let detail: Vec<String> = findings.into_iter().map(|f| f.message).collect();
    Some((
        true,
        format!(
            "spec.extraArgs carries kopia flags Kopiur refuses; backups still pass them \
             unchanged, but the next edit of spec.extraArgs is refused until they are \
             removed: {}",
            detail.join("; ")
        ),
    ))
}

/// Fold [`kopia_args_state`] into the status conditions, with a Warning Event
/// on the flip to `True` only (a steady state does not re-publish).
pub(super) async fn kopia_args_conditions(
    ctx: &Context,
    config: &SnapshotPolicy,
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    generation: Option<i64>,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    let Some((refused, message)) = kopia_args_state(&config.spec, existing) else {
        return conditions;
    };
    let was_refused = existing
        .iter()
        .any(|c| c.type_ == crate::consts::UNSUPPORTED_KOPIA_ARGS_CONDITION && c.status == "True");
    if refused && !was_refused {
        io::publish_warning_event(
            ctx,
            config,
            crate::consts::UNSUPPORTED_KOPIA_ARGS_REASON,
            crate::consts::FIX_EXTRA_ARGS_ACTION,
            &message,
        )
        .await;
    }
    io::upsert_condition(
        &conditions,
        crate::consts::UNSUPPORTED_KOPIA_ARGS_CONDITION,
        refused,
        if refused {
            crate::consts::UNSUPPORTED_KOPIA_ARGS_REASON
        } else {
            crate::consts::KOPIA_ARGS_SUPPORTED_REASON
        },
        &message,
        generation,
    )
}

/// **Pure-ish** (no IO): the deep-verify scratch no-op state to surface, over
/// every READY target — any repo whose MERGED scratch config ignores its
/// storageClass flags the policy; else the first evaluable state so the
/// condition self-clears.
pub(super) fn select_scratch_state(
    config: &SnapshotPolicy,
    ready: &[&PolicyRepoTarget],
) -> Option<crate::verification::ScratchStorageClassState> {
    let v = config.spec.verification.as_ref()?;
    let mut first = None;
    for t in ready {
        match crate::verification::scratch_storage_class_state(&t.repo, v) {
            Some(st) if st.ignored => return Some(st),
            Some(st) if first.is_none() => first = Some(st),
            Some(_) | None => {}
        }
    }
    first
}

/// Build the final guarded status body: observedGeneration + conditions +
/// `lastSuccessfulSnapshot` (only when known — never thrashed with null) +
/// `repositorySummary` + the folded multi-repo verification state.
///
/// Multi-repo verification writes: the folded `verification` Vec, the flat
/// `lastVerified` (the fold's MIN — explicit `null` ONCE when it regresses to
/// unknown while a prior value exists, e.g. a just-added unverified repo),
/// and per-key `null`s pruning `verificationStamps` entries for repositories
/// no longer in the spec. A single-repo policy that previously was multi gets
/// its multi-only surfaces (`verification`, `verificationStamps`) nulled once.
/// Every conditional is keyed off the PRIOR status so the steady-state body
/// compares equal and the guarded write stays a no-op.
///
/// [`VerifyFold::Undecided`] names none of those keys: a merge patch that does
/// not mention a key leaves it exactly as it was, which is the whole point —
/// see that variant for why preserving a possibly-orphaned stamp is the safe
/// error and deleting a live one is not.
///
/// #871: `runs` (this pass's per-cell fold) is written as `runOutcome` —
/// `cells` (a merge patch replaces the whole array, so a pruned cell
/// disappears; an emptied array is an explicit `null`) and `foldedAt`. A fold
/// with neither clears a prior `runOutcome` once.
pub(super) fn final_status_body(
    config: &SnapshotPolicy,
    generation: Option<i64>,
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
    last_successful: Option<&str>,
    repo_targets: &[&RepositoryRef],
    folded: &VerifyFold,
    runs: &PolicyRunFold,
) -> Result<serde_json::Value> {
    let names: Vec<&str> = repo_targets.iter().map(|r| r.name.as_str()).collect();
    let mut status = serde_json::json!({
        "observedGeneration": generation,
        "conditions": conditions,
        "repositorySummary": repository_summary_string(&names),
    });
    if let Some(ts) = last_successful {
        status["lastSuccessfulSnapshot"] = serde_json::json!(ts);
    }
    let prior = config.status.as_ref();
    if !runs.cells.is_empty() || runs.folded_at.is_some() {
        let cells = match runs.cells.is_empty() {
            true => serde_json::Value::Null,
            false => serde_json::to_value(&runs.cells)?,
        };
        status["runOutcome"] = serde_json::json!({
            "cells": cells,
            "foldedAt": runs.folded_at,
        });
    } else if prior.is_some_and(|s| s.run_outcome.is_some()) {
        status["runOutcome"] = serde_json::Value::Null;
    }
    match folded {
        VerifyFold::Grid(mv) => {
            if mv.publish_entries {
                status["verification"] = serde_json::to_value(&mv.folded.entries)?;
            } else if prior.is_some_and(|s| !s.verification.is_empty()) {
                // multi -> single-repo-with-fan-out edit: the per-repo Vec has
                // no meaning here, and would otherwise linger forever.
                status["verification"] = serde_json::Value::Null;
            }
            let prior_flat = prior.is_some_and(|s| s.last_verified.is_some());
            match (&mv.folded.flat, prior_flat) {
                (Some(ts), _) => status["lastVerified"] = serde_json::json!(ts),
                // Regressed to unknown while a prior value exists: clear it
                // once, then stay silent. This is also what clears the #456
                // false-pass timestamp on a selector policy's FIRST fan-out
                // reconcile — the pre-fix flat `lastVerified` was stamped by a
                // pathless quick verify that matched zero manifests and exited
                // 0, so it is not proof of anything and must not anchor the
                // catch-up.
                (None, true) => status["lastVerified"] = serde_json::Value::Null,
                (None, false) => {}
            }
            let repo_keys: std::collections::BTreeSet<&str> =
                mv.current_repos.iter().map(|(_, k)| k.as_str()).collect();
            let member_keys: std::collections::BTreeSet<&str> =
                mv.members.iter().map(String::as_str).collect();
            let stale: serde_json::Map<String, serde_json::Value> = prior
                .map(|s| {
                    s.verification_stamps
                        .keys()
                        .filter(|k| {
                            !crate::verification::stamp_key_live(k, &repo_keys, &member_keys)
                        })
                        .map(|k| (k.clone(), serde_json::Value::Null))
                        .collect()
                })
                .unwrap_or_default();
            if !stale.is_empty() {
                status["verificationStamps"] = serde_json::Value::Object(stale);
            }
        }
        VerifyFold::Flat => {
            // multi→single edit: the multi-only surfaces would otherwise
            // linger forever. Null them exactly once (conditional on the prior
            // status actually carrying them).
            if prior.is_some_and(|s| !s.verification.is_empty()) {
                status["verification"] = serde_json::Value::Null;
            }
            if prior.is_some_and(|s| !s.verification_stamps.is_empty()) {
                status["verificationStamps"] = serde_json::Value::Null;
            }
        }
        // Name NOTHING verification-related. This pass observed no cell, so it
        // has nothing to say. Falling into the `Flat` arm instead — which is
        // what an empty member set used to do — deleted a working policy's
        // whole stamp map on a one-reconcile selector blip (S1) while leaving
        // its `lastVerified` claim standing over the hole (F2).
        VerifyFold::Undecided => {}
    }
    Ok(status)
}

/// Warn-only: surface a deep-verify scratch `storageClassName` that is a silent
/// no-op (set with no effective `capacity` → an `emptyDir`, which has no
/// StorageClass). Folded into the SAME status patch as set_ready (single writer,
/// no two-writer flip-flop) and upserted in place so it self-clears (True→False)
/// when a capacity is added. The Warning Event fires only on the flip to True, so
/// a steady Ignored state doesn't re-publish every reconcile. Evaluated over
/// every READY repository for the multi-repo shape (any repo whose merged
/// scratch config is a no-op flags it).
pub(super) async fn scratch_conditions(
    pass: &PolicyPass<'_>,
    ready: &[&PolicyRepoTarget],
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    let Some(state) = select_scratch_state(pass.config, ready) else {
        return conditions;
    };
    let was_ignored = pass
        .existing
        .iter()
        .find(|c| c.type_ == crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_CONDITION)
        .is_some_and(|c| c.status == "True");
    if state.ignored && !was_ignored {
        io::publish_warning_event(
            pass.ctx,
            pass.config,
            crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_REASON,
            crate::consts::SET_SCRATCH_CAPACITY_ACTION,
            &state.message,
        )
        .await;
    }
    io::upsert_condition(
        &conditions,
        crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_CONDITION,
        state.ignored,
        if state.ignored {
            crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_REASON
        } else {
            crate::consts::SCRATCH_STORAGE_CLASS_HONORED_REASON
        },
        &state.message,
        pass.generation,
    )
}
