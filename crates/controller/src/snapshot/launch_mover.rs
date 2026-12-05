//! The mover a launch runs as: its effective securityContext (explicit or
//! inherited, #464) and the hold's heal, the merged `ResolvedMover`, the
//! recorded identity tag, and the privileged-mover gate.
//!
//! ORDER IS LOAD-BEARING: the #464 inherit heal runs the instant the resolve
//! that proves a hold stale succeeds, and every conditions writer after it
//! seeds from a live re-read. `io::tests::work_gate_parks` pins that ordering
//! across this file, `launch_creds.rs` and `launch_job.rs`, so keep the
//! functions in pass order.

use kube::{Resource, ResourceExt};

use kopiur_mover::workspec::{MoverWorkSpec, Operation};

use crate::config;
use crate::consts::{
    ALLOW_PRIVILEGED_MOVER_ACTION, MOVER_PERMITTED_CONDITION, PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
};
use crate::error::{Error, Result};
use crate::io;
use crate::jobs::{self, VolumeMountSpec};

use super::{
    Admitted, Pass, Recipe, assess_backup_security_context, recorded_meta, report_inherit_outcome,
};

/// The mover a launch runs as, resolved ONCE and threaded through every
/// consumer in the launch pipeline so none of them can disagree about what this run asked for.
pub(super) struct LaunchMover {
    /// THE recipe mover for this run: `Snapshot.spec.mover` merged field-wise OVER the
    /// policy's (#464), so an ad-hoc one-shot can adjust resources/cache budgets/
    /// securityContext/TTL without editing the shared, GitOps-managed SnapshotPolicy.
    /// Computed ONCE and threaded through every consumer — the inherit resolution,
    /// the privileged gate, `resolve_mover`, the recorded `kopiur-meta` identity and the
    /// inherit-outcome report — so none of them can disagree about what this run asked
    /// for. The repository's `moverDefaults` still enters UNDERNEATH it inside
    /// `resolve_mover`, giving the full ladder
    /// `hardened ⊂ moverDefaults ⊂ inherited ⊂ policy.mover ⊂ snapshot.mover`.
    pub(super) recipe_mover: Option<kopiur_api::common::MoverSpec>,
    /// The effective container + pod security contexts — explicit, or inherited
    /// from a workload pod — and what inheriting achieved.
    pub(super) mover_security: io::ResolvedMoverSecurity,
    /// `hardened ⊂ moverDefaults ⊂ recipe`, with `privilegedMode` applied.
    pub(super) resolved_mover: kopiur_api::common::ResolvedMover,
    pub(super) privileged_mode: Option<bool>,
}

/// The backup source PVC (if any), which powers the `pvcConsumer` auto-derive
/// mode and the securityContext-compatibility assessment. Pure.
fn backup_source_claim(source_volume: Option<&VolumeMountSpec>) -> Option<&str> {
    source_volume.and_then(|v| match &v.source {
        jobs::MountSource::Pvc { claim_name } => Some(claim_name.as_str()),
        jobs::MountSource::Nfs { .. } => None,
    })
}

/// Resolve the mover's EFFECTIVE security context once, heal a standing
/// inherit hold, and merge the repository's `moverDefaults` under it.
pub(super) async fn resolve_launch_mover(
    pass: &Pass<'_>,
    recipe: &Recipe,
    source_volume: Option<&VolumeMountSpec>,
) -> Result<LaunchMover> {
    let (ctx, backup, api, namespace, _) = pass.parts();
    let (config, repo) = (&recipe.config, &recipe.repo);
    // Resolve the mover's EFFECTIVE security context once: the explicit
    // `securityContext`, or the one inherited from a workload pod via
    // `inheritSecurityContextFrom`. Both the privileged-mover gate and the Job use it,
    // so an inherited root context is gated exactly like an explicit one.
    // The effective container + pod security contexts — explicit, or both inherited
    // from a workload pod via `inheritSecurityContextFrom`. The backup source PVC (if any)
    // powers the `pvcConsumer` auto-derive mode.
    let source_pvc = backup_source_claim(source_volume);
    let recipe_mover = kopiur_api::snapshot::effective_backup_mover(&backup.spec, &config.spec);
    let mover_security = match io::resolve_mover_security_contexts(
        &ctx.client,
        namespace,
        recipe_mover.as_ref(),
        source_pvc,
        // `inheritSecurityContextFrom.snapshot` is restore-only (admission-rejected
        // on SnapshotPolicy AND on Snapshot), so a backup never has a recorded source
        // to pass.
        None,
    )
    .await
    {
        Ok(s) => s,
        // A live-pod inherit that resolved NOTHING and has no pinned fallback identity
        // (#464): the workload is scaled to zero — precisely when a quiesced backup is
        // most useful — or the selector matches nothing. Park it behind the registered
        // `SecurityContextResolved=False` gate with a message naming the selector, then
        // requeue on the slow structural cadence. A bare `?` here surfaced a generic,
        // condition-less `MissingDependency` that re-checked every 30s forever.
        Err(Error::InheritSourceMissing(msg)) => {
            io::park_on_inherit_source_missing(api, backup, ctx, &msg).await?;
            return Err(Error::InheritSourceMissing(msg));
        }
        Err(e) => return Err(e),
    };
    // The hold's healing half (#464), the instant the resolve that parks it SUCCEEDS.
    //
    // A run parked on `SecurityContextResolved=False` is the SAME object that proceeds once
    // the workload is back, so the gate must clear or `doctor` keeps reporting "blocked …
    // will wait forever" — it suppresses a stale gate only on a TERMINAL phase, and this one
    // parks at `Pending`. Writes nothing at all unless a hold is actually standing, so a run
    // that was never held stays byte-identical.
    //
    // Placed HERE, not after the privileged/credentials gates later in the pass, because `doctor`
    // (`first_gate`) returns on the FIRST registered `Fail` row it meets in an array
    // `upsert_condition_status` only ever APPENDS to — so a stale `SecurityContextResolved=
    // False` written earliest in the object's life outranks every later gate FOREVER, and
    // three of the paths this used to sit behind (the repository-not-Ready park, the
    // Maintenance-cache preflight, and `pool_gate`'s `Parked` arm) carry no registered row
    // at all while leaving the object non-terminal. Healing late meant the GitOps bring-up
    // case — workload scaled to zero, then up, with the credential Secret still missing —
    // diagnosed "scale the workload up" for a workload that was already up.
    //
    // What makes that safe is that EVERY conditions writer after this point seeds from a live
    // re-read (`io::live_conditions`/`live_conditions_and_status`/
    // `clear_work_condition_if_stale`), not from the reconcile-start copy, because a
    // `conditions` patch REPLACES the array. Adding a later writer that seeds from the
    // start-of-pass copy re-opens the bug, and
    // `io::tests::the_inherit_heal_precedes_every_non_terminal_gate_it_could_shadow`
    // pins the ordering half.
    io::heal_inherit_source_missing(api, backup).await?;
    let (effective_sc, effective_pod_sc) = mover_security.contexts.clone();
    let privileged_mode = recipe_mover.as_ref().and_then(|m| m.privileged_mode);

    // Field-wise merge the repository's moverDefaults under the recipe's effective
    // contexts/resources/cache: `hardened ⊂ moverDefaults ⊂ recipe` (ADR-0004 §1/§2).
    // Both the privileged-mover gate (`gate_privileged_mover`) and the Job run on the
    // MERGED result, so an elevation introduced by moverDefaults is gated too, and a
    // partial recipe override
    // can only tighten (never drops the hardened drop:[ALL]/seccomp).
    // Recipe `mover.ttlSecondsAfterFinished` wins over the repo default (§12).
    let resolved_mover = kopiur_api::common::resolve_mover_spec_with_contexts(
        repo.mover_defaults.as_ref(),
        recipe_mover.as_ref(),
        effective_sc.as_ref(),
        effective_pod_sc.as_ref(),
    );
    // `privilegedMode` grants a ROOT backup (`runAsUser: 0`, set by the user — it never
    // changes the UID) DAC_OVERRIDE so it can read files owned by any uid/gid (#552); for
    // any other UID it is inert and warns. Applied BEFORE the identity is recorded and the
    // gate runs, so both see what the Job will actually run as.
    // Re-published on every pre-launch pass by design: the kube-runtime Recorder folds an
    // identical Event (same reason/note/regarding, within its TTL) into ONE object with a
    // climbing `series.count` (`io::event_ref` strips the churning resourceVersion so the
    // key matches), so this never mints a new Event per pass.
    let (resolved_mover, privileged_effect) = resolved_mover
        .with_privileged_mode_effect(privileged_mode, kopiur_api::common::MoverOperation::Backup);
    if let Some(msg) = privileged_effect.warning() {
        io::publish_warning_event(ctx, backup, "PrivilegedModeInert", "Reconcile", &msg).await;
    }
    Ok(LaunchMover {
        recipe_mover,
        mover_security,
        resolved_mover,
        privileged_mode,
    })
}

/// Record the RESOLVED mover identity on the kopia snapshot itself (the
/// `kopiur-meta` tag) and return it for `status.recorded` — one value feeds
/// both, so the tag and the status can never diverge.
pub(super) fn stamp_recorded_meta(
    work_spec: &mut MoverWorkSpec,
    mover: &LaunchMover,
) -> Result<kopiur_api::RecordedSnapshotMeta> {
    let LaunchMover {
        recipe_mover,
        mover_security,
        resolved_mover,
        ..
    } = mover;
    // Record the RESOLVED mover identity on the kopia snapshot itself (the
    // `kopiur-meta` tag) AND on `status.recorded` (`record_launch`) — one value feeds both,
    // so the tag and the status can never diverge. This is what lets a restore
    // on a rebuilt cluster (workload not deployed, nothing in etcd) reproduce
    // the identity the data expects.
    let recorded = recorded_meta(
        resolved_mover,
        &mover_security.outcome,
        recipe_mover.as_ref(),
    );
    match &mut work_spec.operation {
        Operation::Snapshot(op) => {
            op.tags.insert(
                kopiur_api::KOPIUR_META_TAG.to_string(),
                kopiur_api::encode_meta_tag(&recorded),
            );
        }
        // build_backup_run constructs Operation::Snapshot by construction; every
        // other variant is an invariant breach, enumerated so a new operation
        // cannot compile into silence here.
        Operation::Restore(_)
        | Operation::PartialRestore(_)
        | Operation::SnapshotDelete(_)
        | Operation::SnapshotDeleteBatch(_)
        | Operation::BootstrapRepository(_)
        | Operation::Maintenance(_)
        | Operation::SnapshotPin(_)
        | Operation::Verify(_)
        | Operation::Replicate(_)
        | Operation::BrowseSession(_)
        | Operation::SnapshotReplicate(_) => {
            return Err(Error::Invariant(
                "build_backup_run produced a non-Snapshot operation".into(),
            ));
        }
    }
    Ok(recorded)
}

/// Privileged-mover gate (ADR §4.11/§G16, VolSync-parity): an elevated mover
/// (root/privileged/added caps/`privilegedMode`, container- OR pod-level) requires
/// the workload namespace to opt in via the
/// `kopiur.home-operations.com/privileged-movers` annotation — a tenant there could
/// otherwise reuse the minted mover SA at that privilege. Refuse with a clear
/// `MoverPermitted=False` condition + Event otherwise.
pub(super) async fn gate_privileged_mover(
    pass: &Pass<'_>,
    admitted: &Admitted,
    mover: &LaunchMover,
) -> Result<()> {
    let (ctx, backup, api, namespace, _) = pass.parts();
    let (resolved_mover, privileged_mode) = (&mover.resolved_mover, mover.privileged_mode);
    let site = &admitted.site;
    // #832: a recipe's tolerations cannot widen where an operator-namespace pod runs.
    let central_ns = match site {
        io::MoverSite::InNamespace => None,
        io::MoverSite::Central(central) => Some(central.namespace.as_str()),
    };
    io::refuse_central_recipe_tolerations(
        kopiur_api::snapshot::effective_backup_mover(&backup.spec, &admitted.recipe.config.spec)
            .as_ref(),
        &format!("Snapshot `{namespace}/{}`", backup.name_any()),
        central_ns,
    )?;
    let unpermitted = if kopiur_api::common::requires_privilege_resolved(
        Some(&resolved_mover.security_context),
        resolved_mover.pod_security_context.as_ref(),
        privileged_mode,
    ) {
        // A central mover pod runs in the operator namespace, so that namespace
        // must opt in as well: the workload namespace cannot consent for it.
        io::privileged_opt_in_missing(&ctx.client, namespace, site.namespace(namespace)).await?
    } else {
        None
    };
    if let Some(gate_ns) = unpermitted.as_deref() {
        return refuse_privileged_mover(pass, admitted, gate_ns).await;
    }
    // Permitted: clear any stale `MoverPermitted=False` from a prior reconcile.
    // Live-based (see `io::clear_work_condition_if_stale`) — the #464 heal ran
    // earlier in the pass (`resolve_launch_mover`) and this patch replaces the array
    // it wrote. `StaleCheck::Live`: the start-of-pass store copy may predate our own
    // `MoverPermitted=False` echo, and
    // a clear skipped here is never revisited once the Job exists (#194).
    io::clear_work_condition_if_stale(
        api,
        backup,
        io::StaleCheck::Live,
        MOVER_PERMITTED_CONDITION,
        "Permitted",
        "the mover is permitted in this namespace",
    )
    .await?;
    Ok(())
}

/// Refuse an elevated mover the namespace has not opted in to: always `Err`
/// (`BlockedOnGrant`), after the guarded condition + Event.
async fn refuse_privileged_mover(
    pass: &Pass<'_>,
    admitted: &Admitted,
    gate_ns: &str,
) -> Result<()> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let (config, repo, repo_ref) = (
        &admitted.recipe.config,
        &admitted.recipe.repo,
        &admitted.recipe.repo_ref,
    );
    let sa = ctx
        .mover_service_account
        .as_deref()
        .unwrap_or(config::DEFAULT_MOVER_NAME);
    // Name the object that actually CARRIES the elevation. The gate (`gate_privileged_mover`) is on
    // the merged mover — correct, so a per-run override cannot bypass the opt-in
    // — but the merge has four authored layers, and telling an operator to edit
    // the policy when the elevation is in their one-shot `Snapshot.spec.mover`
    // (#464) sends them to a spec with nothing elevated in it. They then reach
    // for the only other fix on offer: annotating the namespace, which
    // permanently grants every future backup there the right to run privileged.
    let policy_name = config.name_any();
    let layer = io::attribute_elevation(
        backup
            .spec
            .mover
            .as_ref()
            .is_some_and(|m| m.requires_privilege()),
        config
            .spec
            .mover
            .as_ref()
            .is_some_and(|m| m.requires_privilege()),
        io::mover_defaults_require_privilege(repo.mover_defaults.as_ref()),
    );
    let (carrier_kind, carrier_name, carrier_field) = match layer {
        io::ElevationLayer::Invocation => ("Snapshot", name, "spec.mover"),
        io::ElevationLayer::Recipe => ("SnapshotPolicy", policy_name.as_str(), "spec.mover"),
        io::ElevationLayer::RepositoryDefaults => (
            repo_ref.kind.kind_str(),
            repo_ref.name.as_str(),
            "spec.moverDefaults",
        ),
        // Nothing is elevated on its own: the context was inherited from a
        // workload pod, or assembled from layers that are each benign. The
        // recipe is where `inheritSecurityContextFrom` is pinned or dropped.
        io::ElevationLayer::Composed => (
            "SnapshotPolicy",
            policy_name.as_str(),
            "spec.mover (including any securityContext it inherits from a workload)",
        ),
    };
    let msg = io::privileged_mover_message(carrier_kind, carrier_name, carrier_field, gate_ns, sa);
    // LIVE base for the array AND the no-op comparison: the #464 inherit heal
    // wrote to this same array moments ago and a `conditions` patch REPLACES
    // it, so the reconcile-start copy would resurrect the hold onto a run
    // whose REAL block is this refusal — and `doctor` would then name the
    // resurrected row instead of the one it is being refused for.
    let (existing, current) = io::live_conditions_and_status(api, name, backup).await;
    let conditions = io::upsert_gate(
        &existing,
        &kopiur_api::gates::PRIVILEGED_MOVER_GATE,
        &msg,
        backup.meta().generation,
    );
    // Guard the write so the refusal counter + Event fire once per real
    // transition, not on every 30 s transient retry while the namespace
    // opt-in is still absent (the message is stable, so a repeat is a
    // true no-op).
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?;
    if wrote {
        ctx.metrics
            .inc_backup_refused(namespace, name, PRIVILEGED_MOVER_NOT_PERMITTED_REASON);
        io::publish_warning_event(
            ctx,
            backup,
            PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
            ALLOW_PRIVILEGED_MOVER_ACTION,
            &msg,
        )
        .await;
    }
    // The blocker is the namespace opt-in annotation an admin adds
    // out-of-band. The Namespace watch (`watch::namespace_to_snapshots`)
    // re-enqueues this Snapshot the moment the annotation lands, so the
    // requeue is only a watch-desync backstop — slow structural cadence,
    // not a 30s hot-loop that re-logs the refusal until a human acts.
    Err(Error::BlockedOnGrant(msg))
}

/// Assess securityContext compatibility and report what inheritance achieved.
/// Best-effort: never fails the launch.
pub(super) async fn assess_launch_security(
    pass: &Pass<'_>,
    mover: &LaunchMover,
    source_volume: Option<&VolumeMountSpec>,
) {
    let (ctx, backup, _, namespace, _) = pass.parts();
    let LaunchMover {
        recipe_mover,
        mover_security,
        resolved_mover,
        ..
    } = mover;
    let source_pvc = backup_source_claim(source_volume);
    // SecurityContext-compatibility (positive-only, best-effort): confirm `True` only when the
    // RESOLVED mover provably can read the source. Every inherit mode goes through the same
    // honest assessment — `pvcConsumer` used to short-circuit to `True` "by construction",
    // which asserted a match from the fact that this branch ran and was wrong whenever the
    // workload pinned no UID (its identity coming from its image) or the inherited container
    // was a sidecar. `unfiltered_pods` reuses the LIST the pvcConsumer resolver already did, so
    // dropping the short-circuit costs no extra API call. Never writes `False`/Event here —
    // that comes certainly from `assess_completed_backup`.
    if let Some(claim) = source_pvc {
        assess_backup_security_context(
            namespace,
            backup,
            claim,
            // The mount the assessment must reason about — already decided, so this
            // costs nothing to thread (`readOnly: false` changes what fsGroup means).
            source_volume.as_ref().is_none_or(|v| v.read_only),
            &resolved_mover.security_context,
            resolved_mover.pod_security_context.as_ref(),
            mover_security.unfiltered_pods.as_deref(),
            ctx,
        )
        .await;
    }

    // Report what inheritance actually achieved, when it achieved something other than what
    // the recipe plainly asked for. The compat condition above answers "can the mover read the
    // source"; this answers "did inheriting do what you think it did" — and its silence is the
    // failure mode that produced the false-`True` bug in the first place.
    report_inherit_outcome(
        namespace,
        backup,
        mover_security,
        resolved_mover,
        // The MERGED recipe mover, not the policy's: the "explicit context" this
        // verdict is computed against must be what THIS run actually asked for, or a
        // Snapshot that overrides `securityContext` gets an inherit verdict derived
        // from the policy's context instead of its own.
        recipe_mover.as_ref(),
        ctx,
    )
    .await;
}
