//! `reconcile_inner` — the live-policy pass, as a flat sequence of named steps
//! (validate → lifecycle → suspend → resolve → ready subset → prune → adopt →
//! status → verify). Each step's body lives in the module that owns its
//! responsibility; this file only orders them and threads the per-pass facts.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::RepositoryRef;
use kopiur_api::{Snapshot, SnapshotPolicy, validate};

use super::adoption_pass::run_adoption;
use super::cascade::handle_policy_lifecycle;
use super::identity::resolved_policy_mirror;
use super::prune::{
    PruneScope, backfill_repository_pins, enforce_gfs_retention, prune_history_rows,
};
use super::prune_guard::policy_cells_folded_through;
use super::readiness::{
    park_all_held, park_suspended, partition_ready, policy_repo_gate_message,
    resolve_policy_targets,
};
use super::retention::latest_successful_end_time;
use super::run_outcome::{
    fold_policy_runs, live_cell_keys, policy_trigger_gate, resolve_cell_members,
};
use super::status::{
    PolicyRunReadiness, final_status_body, kopia_args_conditions, policy_ready_conditions,
    scratch_conditions,
};
use super::trigger_gate::trigger_prune_hold;
use super::trigger_mint::run_trigger_pass;
use super::verify_fold::{fold_multi_verification, record_verified_gauge};
use super::verify_schedule::{VerifySteps, run_verify_steps, verify_members_logged};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// The per-pass facts every step of a live reconcile reads: who the policy is,
/// where its status lives, and the status as the cache saw it at pass start.
pub(super) struct PolicyPass<'a> {
    pub(super) ctx: &'a Context,
    pub(super) config: &'a SnapshotPolicy,
    pub(super) api: Api<SnapshotPolicy>,
    pub(super) namespace: String,
    pub(super) name: String,
    pub(super) generation: Option<i64>,
    /// The conditions as stored at pass start — the base every condition
    /// write below folds onto.
    pub(super) existing: Vec<Condition>,
    /// Every status write below is guarded against the cached status: this
    /// reconciler re-runs on each referenced-repository event (the
    /// `repository_to_policies` fan-out), so a steady-state pass must issue zero
    /// PATCHes — both to avoid the status-churn self-trigger class and to keep a
    /// repo event storm from multiplying into apiserver writes per policy.
    pub(super) current: Option<serde_json::Value>,
}

impl<'a> PolicyPass<'a> {
    pub(super) fn new(
        ctx: &'a Context,
        config: &'a SnapshotPolicy,
        api: Api<SnapshotPolicy>,
        namespace: String,
        name: String,
    ) -> Self {
        let existing = config
            .status
            .as_ref()
            .map(|s| s.conditions.clone())
            .unwrap_or_default();
        PolicyPass {
            ctx,
            config,
            api,
            namespace,
            name,
            generation: config.metadata.generation,
            existing,
            current: serde_json::to_value(&config.status).ok(),
        }
    }

    /// One guarded status merge-patch ([`io::patch_status_if_changed`] against
    /// the pass-start status), so a steady-state pass writes nothing.
    pub(super) async fn patch_guarded(&self, body: serde_json::Value) -> Result<()> {
        io::patch_status_if_changed(&self.api, &self.name, self.current.as_ref(), body).await?;
        Ok(())
    }
}

/// Defensive re-validation, then every repository this recipe targets: one for
/// the classic single-repo shape, 1-8 for the multi-repository fan-out. The
/// neither/both shapes come back as the exactly-one-of validation error
/// (defensive re-check — the validator already refused them). The `bool` is
/// [`kopiur_api::is_multi_repo`].
fn policy_repo_refs(config: &SnapshotPolicy) -> Result<(Vec<&RepositoryRef>, bool)> {
    let errs = validate::validate_backup_config(&config.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }
    let repo_targets: Vec<&RepositoryRef> = match kopiur_api::policy_repositories(&config.spec)
        .map_err(|e| Error::Validation(e.to_string()))?
    {
        kopiur_api::PolicyRepositories::Single(r) => vec![r],
        kopiur_api::PolicyRepositories::Multi(rs) => rs.iter().collect(),
    };
    Ok((repo_targets, kopiur_api::is_multi_repo(&config.spec)))
}

/// **Pure.** The pass's requeue: the steady 300s cadence, shortened by a due
/// verification, by the readiness-poll cadence while part of the fleet is down,
/// by a fresh adoption wave, and to 60s while a `spec.trigger.manual` token
/// waits `Pending` (a PVC starting to match is not an event this reconciler
/// watches).
fn policy_requeue(
    verify_requeue: Option<std::time::Duration>,
    all_ready: bool,
    adoption_requeue: Option<std::time::Duration>,
    trigger_pending: bool,
) -> std::time::Duration {
    let steady = std::time::Duration::from_secs(300);
    let base = match verify_requeue {
        Some(verify_requeue) => steady.min(verify_requeue),
        None => steady,
    };
    // A not-ready subset keeps the prompt readiness-poll cadence so recovery is
    // observed quickly (same 15s the all-parked path uses).
    let base = if all_ready {
        base
    } else {
        base.min(std::time::Duration::from_secs(15))
    };
    // A fresh adoption wave / scan request pulls the next reconcile in sooner
    // (belt — the policy/repository watches usually re-trigger before this).
    let base = match adoption_requeue {
        Some(a) => base.min(a),
        None => base,
    };
    match trigger_pending {
        true => base.min(std::time::Duration::from_secs(60)),
        false => base,
    }
}

pub(super) async fn reconcile_inner(config: &SnapshotPolicy, ctx: &Context) -> Result<Action> {
    let (repo_targets, is_multi) = policy_repo_refs(config)?;

    let namespace = config
        .namespace()
        .ok_or_else(|| Error::Invariant("SnapshotPolicy has no namespace".into()))?;
    let name = config.name_any();
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), &namespace);

    // Deletion trumps suspend: a suspended policy that is deleted still
    // cascades onto its Snapshot children, so this is checked BEFORE the
    // suspend branch below.
    if let Some(action) = handle_policy_lifecycle(ctx, &api, config, &namespace, &name).await? {
        return Ok(action);
    }
    let pass = PolicyPass::new(ctx, config, api, namespace, name);

    // §14(e): a suspended SnapshotPolicy is skipped entirely (no identity re-pin, no
    // retention prune). Surface `Ready=False`/`Reconciling=False` so GitOps sees a
    // deliberate pause rather than a hang, then back off long.
    if config.spec.suspend {
        return park_suspended(&pass).await;
    }

    // 1. Resolve each target repository and the identity UNDER that repository's
    //    CEL `identityDefaults` (the unit of identity is (repo, identity) — a
    //    multi-repo policy legitimately has N identities). This runs on EVERY
    //    reconcile, not just once at admission: it re-renders from the LIVE
    //    repository's `identityDefaults` (ADR-0004 §5) each time, so
    //    `status.resolved` mirrors the current resolution rather than freezing
    //    the first one. What keeps an already-snapshotted policy from silently
    //    re-identifying is the fork guard at admission (`IdentityWouldFork`/
    //    `RepositoryIdentityWouldFork`), not this pin.
    let targets = resolve_policy_targets(&pass, &repo_targets).await?;
    // status.resolved mirror: the single-repo shape pins its one resolution,
    // exactly as before (byte-identical wire — `repositories` elides empty).
    // A multi-repo policy mirrors the per-repo `ResolvedPolicy.repositories`
    // wire (#368 M9/M10): one entry per member carrying the identity resolved
    // under THAT repository's `identityDefaults` — the admission fork guard's
    // per-repo baseline — with the top-level `identity` deliberately absent
    // rather than silently mirroring repository #1's identity as "the" identity.
    let resolved_mirror = resolved_policy_mirror(is_multi, &targets);
    pass.patch_guarded(serde_json::json!({ "resolved": resolved_mirror }))
        .await?;

    // Enumerate this policy's Snapshots BEFORE the repository-readiness gate
    // below: retention (further down) needs the population even while the
    // repository is not Ready. Served from the Snapshot reflector store when
    // synced, live CONFIG_LABEL LIST otherwise (#382 M3 — `io::snapshot_children`
    // filters namespace AND label, C4). The slice is INCLUSIVE of terminating
    // rows (C1 scoping — `own_snapshot_ids_and_history` needs them); the
    // kept-set computation inside `backups_to_delete` applies the exclusion.
    // The `kopiur_snapshot_consecutive_failures` / `kopiur_snapshots_live`
    // gauges are no longer written here — they are store-backed observables derived
    // from the Snapshot reflector store at collection time (M6, #345), which is
    // what freeze-proofs them: they keep updating even when this reconcile stops
    // running (e.g. the repository left `Ready`, exactly when the streak matters
    // most), and a deleted policy's series vanish instead of lingering (#172/#175).
    let backup_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &pass.namespace);
    let backups =
        io::snapshot_children(ctx, &pass.namespace, io::ChildOwner::Policy(&pass.name)).await?;

    // §2 dependent gating, refined to the READY SUBSET (#368 M10): partition
    // the targets by repository readiness. The ready subset keeps processing
    // (retention, adoption, verification); the not-ready subset is surfaced via
    // the registered structural gate (`RepositoriesReady=False` /
    // `RepositoryNotReady`, `kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE`)
    // so `kubectl kopiur doctor` sees the park (#359). With NO ready repository
    // — which is every not-ready single-repo policy — the reconciler parks
    // exactly as before (Reconciling + 15s requeue), now with the gate as the
    // one condition truth for the block.
    // #689: a SUSPENDED repository is held out of the ready subset too (its
    // phase can still read `Ready`): suspend pauses retention prunes and
    // verification against it, and the gate message names it as suspended.
    let (ready, held) = partition_ready(&pass, &targets).await?;
    let all_ready = held.is_empty();
    let gate_message = policy_repo_gate_message(&held);
    if ready.is_empty() {
        return park_all_held(&pass, &held, &gate_message).await;
    }
    // The normalized repo keys the ready subset covers — the execution filter
    // for repo-touching work (prunes) while part of the fleet is down.
    let ready_keys: std::collections::BTreeSet<String> = ready
        .iter()
        .map(|t| kopiur_api::common::repo_key(&t.rref, &pass.namespace))
        .collect();

    // §3: surface the most recent successful child Snapshot timestamp (backs the
    // LAST-SNAPSHOT column + the staleness alert). Deterministic (the max endTime
    // over this policy's Succeeded Snapshots), so an unchanged value is a no-op
    // patch. Computed from the `backups` slice fetched once above (#382 M1 —
    // this was a second, byte-identical CONFIG_LABEL LIST).
    let last_successful = latest_successful_end_time(&backups);
    // Does this policy have a verifiable backup yet? Backs the #168 verification gate
    // below (captured before `last_successful` is consumed by the status patch).
    let has_successful_snapshot = last_successful.is_some();

    // The (repository x member) cells, resolved ONCE per pass and shared by
    // the #871 run-outcome fold (below) and verification (further down). The
    // live cell set is in the verification stamp-key space; `None` means this
    // pass cannot tell (a selector that matched nothing), so no cell is pruned.
    let members = resolve_cell_members(ctx, config, &pass.name).await?;
    let live_cells = live_cell_keys(config, &repo_targets, members.as_deref(), &pass.namespace);
    // #871: the prune guard reads the RECORDED (pre-fold) cells, so a counted
    // failure is pruned only on a pass AFTER the one that recorded it.
    let folded_through = policy_cells_folded_through(
        Some(config),
        &backups,
        kopiur_api::consts::effective_failed_jobs_history_limit(None),
    );

    // 2. Enforce GFS retention over this policy's Snapshots (the Snapshot finalizer
    //    governs the kopia snapshot itself). The LIST happens above the
    //    repository-readiness gate — only the prune is conditional. `retention: None`
    //    deliberately means "never prune" (see `validate::snapshot`).
    let scope = PruneScope {
        backup_api: &backup_api,
        backups: &backups,
        ready_keys: &ready_keys,
        all_ready,
        policy: &pass.name,
        folded_through: &folded_through,
        trigger_hold: &trigger_prune_hold(config),
    };
    // Single→multi edit convergence (#368): promote each produced child's
    // run-time repository pin (`status.resolved.repository`) to the mint-time
    // spec pin the multi-repo retention buckets key on. Pure decision
    // ([`repository_pin_backfill_patches`]), SSA execution under a dedicated
    // field manager, bounded batch, idempotent — a no-op for every already-
    // pinned (or pin-less) row, so steady state issues zero writes.
    if is_multi {
        backfill_repository_pins(&scope).await?;
    }
    // Bound the `Unchanged` rows FIRST and unconditionally: they accumulate
    // whether or not `spec.retention` is configured, because GFS never sees
    // them (no manifest, so no retention view). `retention: None` means "never
    // prune real restore points" — it does not mean "hoard empty ones".
    prune_history_rows(&scope, is_multi).await?;
    if let Some(retention) = config.spec.retention.as_ref() {
        enforce_gfs_retention(&pass, &scope, retention, is_multi).await?;
    }

    // §5 (M6): auto-adopt discovered snapshots whose resolved identity matches
    // this recipe. Runs AFTER the retention block (inv. 6) and consumes a
    // SEPARATE cluster-wide LIST — the retention pass above already acted on the
    // `backups` LIST taken before adoption, so one reconcile never both adopts
    // and prunes the same rows (the newly-adopted rows are first seen by the
    // NEXT pass's retention). `Some(requeue)` after a wave / scan request.
    let adoption_requeue = run_adoption(&pass, &ready, is_multi, &backups).await?;

    // #368 M10: fold the verify movers' entry-keyed stamps into the per-repo
    // `status.verification` Vec (multi only; the controller is the vec's single
    // writer — see `verification::fold_verification`). `None` for the classic
    // single-repo shape, whose flat `lastVerified` the mover stamps directly.
    let verify_members = verify_members_logged(config, &pass.name, members.as_deref());
    let folded = fold_multi_verification(
        config,
        is_multi,
        &repo_targets,
        &verify_members,
        &pass.namespace,
    );

    // Final status: Ready when every repository is (Reconciling + the
    // registered `RepositoriesReady` gate otherwise), the observedGeneration,
    // the §3 lastSuccessfulSnapshot, the `repositorySummary` print column, and
    // the folded per-repo verification state.
    // #871: fold every counted terminal child into its cell (monotonic), then
    // LastRunSucceeded always / Ready only under `readiness.mode: RunOutcome`.
    let runs = fold_policy_runs(config, &backups, live_cells.as_ref(), chrono::Utc::now());
    // #871 `spec.trigger.manual`: mint / fold the current token's run. It
    // mints only when EVERY repository is ready (the frozen cell set spans all
    // of them); a partial fleet leaves a fresh token `Pending`, and the
    // repository hold below keeps its precedence over the trigger gate.
    let trigger_status = run_trigger_pass(&pass, all_ready, &backups).await?;
    let trigger = policy_trigger_gate(config, trigger_status.as_ref(), &backups);
    let conditions = policy_ready_conditions(
        &pass.existing,
        pass.generation,
        all_ready,
        held.ready_reason(),
        &gate_message,
        &PolicyRunReadiness {
            readiness: kopiur_api::common::effective_policy_readiness(
                config.spec.readiness.as_ref(),
            ),
            health: &runs.health,
            trigger: &trigger,
        },
    );
    let conditions = scratch_conditions(&pass, &ready, conditions).await;
    let conditions =
        kopia_args_conditions(ctx, config, conditions, &pass.existing, pass.generation).await;
    let mut status = final_status_body(
        config,
        pass.generation,
        conditions,
        last_successful.as_deref(),
        &repo_targets,
        &folded,
        &runs,
    )?;
    if let Some(t) = &trigger_status {
        let stored = config.status.as_ref().and_then(|s| s.trigger.as_ref());
        status["trigger"] = super::trigger::trigger_status_patch(stored, t)?;
    }
    pass.patch_guarded(status).await?;

    record_verified_gauge(ctx, config, &folded);

    // §4: first-class verification scheduling. When `spec.verification` is set, the
    // policy reconciler doubles as the verify scheduler (mirroring the Maintenance
    // kernel): it spawns per-slot quick/deep verify Jobs and tracks them — one per
    // READY repository for the multi-repo shape (#368 M10), each anchored on ITS
    // OWN per-repo lastVerified. When absent, `verify_step` is a no-op (None) and
    // the steady 300s requeue applies. Otherwise requeue on the shorter of the
    // steady cadence and the verify cadence so a due verification fires on time.
    let verify = run_verify_steps(
        config,
        ctx,
        &pass.namespace,
        &VerifySteps {
            ready: &ready,
            folded: folded.grid(),
            members: &verify_members,
            backups: &backups,
            has_successful_snapshot,
        },
    )
    .await;
    // #892: surface a verify waiting behind its repository's verify cap as the
    // separate `VerificationQueued` condition (never on the mover-owned
    // `Verified`), on the transition only. Recorded even when a cell failed,
    // so a standing `True` heals; the cell's error is returned after it.
    let recorded = super::verify_queue::record_verification_queued(&pass, &verify.queue).await;
    if let Some(err) = verify.error {
        // Only one error can be returned. The cell's is the one the user has
        // to act on; the bookkeeping failure is logged, not lost.
        if let Err(record_err) = recorded {
            tracing::warn!(
                policy = %pass.name,
                namespace = %pass.namespace,
                error = %record_err,
                "could not record the VerificationQueued condition in a pass where a \
                 verification also failed; the next pass retries"
            );
        }
        return Err(err);
    }
    recorded?;
    Ok(Action::requeue(policy_requeue(
        verify.requeue,
        all_ready,
        adoption_requeue,
        super::trigger::trigger_pending(trigger_status.as_ref().and_then(|t| t.phase.as_ref())),
    )))
}
