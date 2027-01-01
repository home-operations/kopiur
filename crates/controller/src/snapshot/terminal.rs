//! The terminal arms of the one-shot run discipline ([`run_decision`]): a
//! Snapshot whose phase is already terminal never mints another mover Job, but
//! its after-run obligations — afterSnapshot hooks, the kstatus heal, staged
//! teardown, credential reap, projection-pin backfill, `spec.pin` — still
//! converge here, each exactly once.

use kube::runtime::controller::Action;

use kopiur_api::common::FailureBlock;
use kopiur_api::snapshot::SnapshotPhase;
use kopiur_api::{Origin, Snapshot};

use crate::context::Context;
use crate::error::Result;
use crate::io;

use super::{
    Pass, RunDecision, TERMINAL_SNAPSHOT_STEADY_REQUEUE, UNKNOWN_PHASE_HOLD_REQUEUE,
    assess_completed_backup, backfill_projection_pin, backup_policy, fail_for_hook,
    mover_failed_message, patch_hook_failure, reap_backup_creds_once, reconcile_pin,
    repository_shaped_failure, resolve_identity_for, resolve_recipe_cached, run_decision,
    run_post_hooks_once, snapshot_ready_status, snapshot_stalled, terminal_stage_teardown,
};

/// One-shot discipline (see [`run_decision`]): route a Snapshot whose phase is
/// terminal (or unreadable) to its arm. `None` is [`RunDecision::Run`]: the
/// caller goes on to observe or launch the mover Job.
pub(super) async fn drive_run_decision(pass: &Pass<'_>, origin: Origin) -> Result<Option<Action>> {
    let backup = pass.backup;
    match run_decision(backup.status.as_ref().and_then(|s| s.phase.as_ref())) {
        RunDecision::Run => Ok(None),
        RunDecision::SucceededSteadyState => succeeded_steady_state(pass, origin).await.map(Some),
        RunDecision::TerminalFailed => terminal_failed(pass).await.map(Some),
        RunDecision::Wait => Ok(Some(wait_hold(pass))),
    }
}

/// [`RunDecision::SucceededSteadyState`]: a terminal success's after-run tail.
async fn succeeded_steady_state(pass: &Pass<'_>, origin: Origin) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let pinned_stage = pass.stage();
    let pinned_site = &pass.pinned_site;
    // Two terminal successes share this arm: `Succeeded` (kopia wrote a
    // manifest this CR owns) and `Unchanged` (kopia deduped, so this CR
    // owns nothing — #351). Everything below is identical for both:
    // afterSnapshot hooks, staged-source teardown, credential reap,
    // projection-pin backfill. They diverge in exactly two places, both
    // marked: the healed phase/reason/message, and pinning — which acts
    // on a manifest an `Unchanged` run does not have.
    let unchanged =
        backup.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&SnapshotPhase::Unchanged);
    // The MOVER stamps `phase: Succeeded`, so the controller's first look
    // at a finished run can already be steady-state — the afterSnapshot
    // hooks (resume/notify) must still run, exactly once. Safe against
    // the re-run hazard this gate exists for: `run_post_hooks_once`
    // self-gates on `status.hooks.postCompletedAt`, so once stamped this
    // is a no-op forever (ADR §4.8).
    if let Some((failure, policy_name)) =
        run_post_hooks_once(backup, ctx, api, namespace, name).await?
    {
        return fail_for_hook(
            ctx,
            backup,
            api,
            namespace,
            name,
            &failure,
            crate::hooks::HookPhase::After,
            &policy_name,
        )
        .await;
    }
    heal_success_kstatus(pass, unchanged).await?;
    // Certain incompleteness signal: the mover recorded source entries kopia
    // EXCLUDED (the ignore-file-errors path — an otherwise-silent partial backup).
    // Flag it once-per-transition. Best-effort; never derails steady-state.
    assess_completed_backup(ctx, api, name, backup).await;
    // Staged-source reap is normally done at the Succeeded transition;
    // re-issuing here covers a crash between the phase patch and the
    // cleanup (idempotent, no-op for Direct). BUT the mover stamps
    // `Succeeded` before its pod exits and before the Job controller
    // marks the Job terminal, so this branch can run while the Job is
    // still Active. Tearing the staged PVC + mover pod down now would
    // strand an unschedulable replacement pod (#103) — gate the reap on
    // the Job being terminal (or already gone).
    if let Some(action) = terminal_stage_teardown(&pinned_stage).await? {
        return Ok(action);
    }
    // The credential copies die with the mover Job, not with this CR (#240).
    // Self-gated by its stamp, so this costs nothing once it has run; if the
    // Job is not terminal yet, the owned-Job watch and the steady-state
    // requeue `reconcile_pin` returns both bring us back.
    reap_backup_creds_once(backup, ctx, api, namespace, name, pinned_site).await?;
    // A Snapshot that succeeded under an older operator carries no projection
    // pin, so its finalizer would strand once the recipe is deleted (#255).
    // This branch is the one every terminal Snapshot passes through on startup.
    backfill_projection_pin(backup, ctx, api, namespace, name).await?;
    if unchanged {
        // `spec.pin` acts on a kopia manifest and this run produced
        // none. The only manifest that matches this identity belongs to
        // the PREVIOUS Snapshot CR; pinning it here would both claim
        // another CR's snapshot and — because kopia rewrites a
        // manifest id on pin — invalidate the id that CR recorded.
        return Ok(Action::await_change());
    }
    // §13(c): spec.pin stays live after the mover Job is gone.
    reconcile_pin(backup, ctx, api, namespace, name, origin).await
}

/// Heal the kstatus of a steady-state success the controller has not finalized.
async fn heal_success_kstatus(pass: &Pass<'_>, unchanged: bool) -> Result<()> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    // The kstatus conditions come from the controller's transition patch
    // (`finalize_succeeded`) — which the mover's own `phase: Succeeded`
    // stamp can race past (the Job-completion reconcile then already
    // sees Succeeded and lands here, never in `observe::job_succeeded`).
    // Heal once: patch ONLY phase + conditions (`snapshot_ready_status`
    // carries no `snapshot` key, so the merge preserves the id/identity
    // the mover recorded). Never call `finalize_succeeded` here: its
    // resolve picks the NEWEST manifest for the source path, and
    // healing N sibling Snapshots after the fact would converge them
    // all onto one shared id — corrupting the CR↔manifest binding the
    // deletion finalizer depends on.
    let ready = backup.status.as_ref().is_some_and(|s| {
        s.conditions
            .iter()
            .any(|c| c.type_ == crate::consts::READY_CONDITION && c.status == "True")
    });
    if ready {
        return Ok(());
    }
    let (phase, reason, message) = success_heal_fields(unchanged);
    // Healing with a hard-coded `Succeeded` here would silently
    // overwrite the mover's `Unchanged` on the very next reconcile
    // — and then `finalize_succeeded`/`reconcile_pin` would go
    // looking for a manifest this CR never created.
    io::patch_status(
        api,
        name,
        snapshot_ready_status(backup, phase, reason, message),
    )
    .await?;
    // The MOVER stamped `phase: Succeeded` (the common in-cluster path,
    // so `finalize_succeeded` never ran) and we are healing the kstatus
    // (`!ready`). Count the terminal transition here — the symmetric
    // partner to the `finalize_succeeded` count; the two paths are
    // mutually exclusive for a given Snapshot, so this fires once per
    // terminal transition in the common path. A reflector-cache-lagged
    // concurrent reconcile can re-observe `!ready` before the healed
    // status lands, adding a bounded duplicate count — never an
    // under-count.
    ctx.metrics.inc_snapshot_completed(
        if unchanged { "unchanged" } else { "succeeded" },
        namespace,
        backup_policy(backup),
    );
    Ok(())
}

/// The healed phase/reason/message for a steady-state success: an `Unchanged`
/// run keeps its own (#351), never a hard-coded `Succeeded`. Pure.
fn success_heal_fields(unchanged: bool) -> (SnapshotPhase, &'static str, &'static str) {
    if unchanged {
        (
            SnapshotPhase::Unchanged,
            "NoChanges",
            "no files changed, so kopia made no new snapshot; the previous one is the \
                         restore point",
        )
    } else {
        (
            SnapshotPhase::Succeeded,
            "SnapshotCreated",
            "the kopia snapshot was created",
        )
    }
}

/// [`RunDecision::TerminalFailed`]: a terminal failure's after-run tail.
async fn terminal_failed(pass: &Pass<'_>) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let pinned_stage = pass.stage();
    let pinned_site = &pass.pinned_site;
    // Resume hooks run even for a FAILED backup (quiesce/resume pairing —
    // a database left locked because the backup failed would turn one
    // incident into two), and the mover may have stamped `Failed` before
    // the controller saw the terminal Job. Self-gated by the stamp; a
    // hook failure here is surfaced on the condition but never masks the
    // primary mover failure.
    if let Some((failure, policy_name)) =
        run_post_hooks_once(backup, ctx, api, namespace, name).await?
    {
        patch_hook_failure(
            ctx,
            backup,
            api,
            name,
            &failure,
            crate::hooks::HookPhase::After,
            &policy_name,
            false,
        )
        .await?;
    }
    heal_failed_kstatus(pass).await?;
    // Reap any CSI staging objects the run created. The primary reap runs
    // at the Failed transition itself (the wedge / staging-failure /
    // Job-failed arms), but a transient API error there — or a crash
    // between the phase patch and the cleanup — would otherwise leak the
    // VolumeSnapshot (holding a backend snapshot) until the CR is deleted,
    // because nothing else re-enters cleanup for a Failed Snapshot. This
    // mirrors the Succeeded steady-state reap: gated on the Job being
    // terminal-or-gone (#103 — reaping under an Active Job strands an
    // unschedulable replacement pod), idempotent no-op once the objects
    // are gone.
    if let Some(action) = terminal_stage_teardown(&pinned_stage).await? {
        return Ok(action);
    }
    // The credential copies die with the mover Job, not with this CR (#240).
    // Unlike the Succeeded arm this one has no steady-state timer, so keep a
    // slow requeue alive until the reap settles rather than leaning on the
    // periodic sweep — which an operator may legitimately have disabled. Once
    // stamped, we go back to `await_change()` and stop polling entirely.
    if !reap_backup_creds_once(backup, ctx, api, namespace, name, pinned_site).await? {
        return Ok(Action::requeue(TERMINAL_SNAPSHOT_STEADY_REQUEUE));
    }
    // `Failed` does NOT imply "no kopia snapshot to delete": a run can create the
    // snapshot, stamp Succeeded + status.snapshot, and only then fail its
    // afterSnapshot hook — `patch_hook_failure` merge-patches phase/conditions and
    // leaves status.snapshot intact. Such a Snapshot still owns real repository
    // data behind a `Delete` finalizer, so it needs the projection pin exactly as
    // much as a Succeeded one. Self-gated, and a no-op when there is no snapshot.
    backfill_projection_pin(backup, ctx, api, namespace, name).await?;
    Ok(Action::await_change())
}

/// Heal the kstatus (and count the completion) of a terminal failure the
/// controller has not finalized yet.
async fn heal_failed_kstatus(pass: &Pass<'_>) -> Result<()> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    // Heal the kstatus for a terminal failure the controller hasn't
    // finalized yet: the mover stamps only `phase: Failed` (+ the failure
    // block) — never the kstatus conditions — so without this a
    // mover-stamped Failed would lack `Stalled=True` and
    // `kubectl wait --for=condition=Stalled` would never fire. A
    // controller-stamped Failed (MoverJobFailed/MoverPodWedged/preflight)
    // already carries `Stalled=True` (see `snapshot_ready_status`), so this
    // is a no-op there. The `wrote` guard is the seam for counting a
    // mover-stamped (or hook-/refusal-stamped) completion — once per
    // terminal transition in the common path; a reflector-cache-lagged
    // concurrent reconcile can re-observe an unhealed status and add a
    // bounded duplicate count, never an under-count. The controller-stamped
    // paths count at their own write site instead.
    if snapshot_stalled(backup) {
        return Ok(());
    }
    // The mover-written failure block (if any) drives both the heal
    // message (byte-stable, derived only from op + class) and the
    // repository-shaped gate on the reverify nudge below.
    let failure = backup.status.as_ref().and_then(|s| s.failure.as_ref());
    let message = match server_refusal(pass, failure).await {
        Some(refusal) => format!("the backup failed: {refusal}"),
        None => mover_failed_message(failure),
    };
    let current = serde_json::to_value(&backup.status).ok();
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        snapshot_ready_status(backup, SnapshotPhase::Failed, "SnapshotFailed", &message),
    )
    .await?;
    if wrote {
        ctx.metrics
            .inc_snapshot_completed("failed", namespace, backup_policy(backup));
        // Mirror the controller-stamped branch's reverify nudge: a
        // mover-stamped Failed is just as likely to mean the backend went
        // away, but this branch never nudged — so an outage first surfaced
        // by a mover-stamped failure didn't accelerate the repository's
        // re-probe (#345). Guarded by `wrote` (once per terminal
        // transition), same best-effort semantics — and gated on the
        // failure actually looking repository-shaped (a broken PVC's
        // NotFound on `snapshot create` proves nothing about the
        // backend, so nudging would be pointless churn).
        if repository_shaped_failure(failure) {
            nudge_repository_reverify(ctx, backup, name, namespace).await;
        }
    }
    Ok(())
}

/// What a kopia server refused, and the commands that allow it, or `None` for every
/// other failure. Best-effort: without the policy or the repository, the generic message
/// has to do.
async fn server_refusal(pass: &Pass<'_>, failure: Option<&FailureBlock>) -> Option<String> {
    if !crate::server_access::refused_by_server(failure) {
        return None;
    }
    let (ctx, backup, _, namespace, _) = pass.parts();
    let (config, _, repo) = resolve_recipe_cached(ctx, backup, namespace).await.ok()?;
    let identity =
        resolve_identity_for(&config, namespace, &repo, backup.spec.source.as_ref()).ok();
    crate::server_access::refusal_message(
        &repo.route().ok()?,
        identity.map(|id| id.to_string()).as_deref(),
        failure,
    )
}

/// [`RunDecision::Wait`]: a watch-desync wait, or a loud hold on a phase this
/// build cannot read.
fn wait_hold(pass: &Pass<'_>) -> Action {
    let (backup, namespace, name) = (pass.backup, pass.namespace.as_str(), pass.name.as_str());
    // Surface loudly rather than parking in silence. `Deleting`/`Discovered`
    // land here as a normal watch-desync wait, but an UNRECOGNIZED phase
    // means version skew (a newer kopiur wrote this object), and a
    // silently-held CR that no diagnostic mentions is exactly the
    // all-green-while-stuck failure of #359. Requeue slowly so the warning
    // repeats and the object self-heals after an operator upgrade.
    if let Some(SnapshotPhase::Unknown(raw)) = backup.status.as_ref().and_then(|s| s.phase.as_ref())
    {
        tracing::warn!(
            namespace = %namespace,
            snapshot = %name,
            phase = %raw,
            "Snapshot has a phase this kopiur version does not recognize; leaving it \
             alone. Fix: finish upgrading the operator."
        );
        return Action::requeue(UNKNOWN_PHASE_HOLD_REQUEUE);
    }
    Action::await_change()
}

/// Best-effort nudge asking this backup's pinned repository to re-verify its
/// backend now (rather than on the next catalog refresh). Called from BOTH
/// terminal-failure stamp sites — controller-stamped `MoverJobFailed` and the
/// mover-stamped `Failed` heal — so an outage accelerates the repository
/// re-probe regardless of who stamped the phase (#345). Best-effort by
/// contract: `request_repository_reverify` is rate-limited (60s per repo) and
/// an error here is logged and swallowed — a nudge failure must never mask the
/// backup failure that triggered it. Resolves the PINNED repository ref, then
/// shares [`io::nudge_repository_reverify`] with the replication/maintenance
/// Job-failed arms.
pub(super) async fn nudge_repository_reverify(
    ctx: &Context,
    backup: &Snapshot,
    name: &str,
    namespace: &str,
) {
    let Some(repo_ref) = backup
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.as_ref())
    else {
        return;
    };
    io::nudge_repository_reverify(ctx, repo_ref, namespace, name).await;
}
