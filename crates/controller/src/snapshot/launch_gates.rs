//! The side-effect-free gates a first launch must clear before it may take a
//! pool slot: a writable repository, an available one, and the user's
//! preflight checks. Each answers `Some(action)` to end the pass.

use std::time::Duration;

use kube::Resource;
use kube::runtime::controller::Action;

use kopiur_api::snapshot::SnapshotPhase;

use crate::error::Result;
use crate::io;

use super::{
    Pass, Recipe, backup_policy, existing_conditions, preflight_expired, readonly_backup_message,
    repository_launch_hold, should_run_preflight, snapshot_ready_status,
};

/// Run the pre-launch gates in order; `Some` ends the pass.
pub(super) async fn pre_launch_holds(pass: &Pass<'_>, recipe: &Recipe) -> Result<Option<Action>> {
    if let Some(action) = refuse_read_only_repository(pass, recipe).await? {
        return Ok(Some(action));
    }
    if let Some(action) = hold_unavailable_repository(pass, recipe).await? {
        return Ok(Some(action));
    }
    gate_preflight(pass, recipe).await
}

/// §11: a ReadOnly repository serves restores only — refuse to create a backup
/// Job. Surface a clear condition + Event and stop (not an error: it's a
/// deliberate, terminal-until-spec-change state, so it is counted in the
/// `kopiur_snapshot_refusals` counter rather than reconcile_errors). Restores
/// remain allowed (the Restore reconciler does not gate on mode).
async fn refuse_read_only_repository(pass: &Pass<'_>, recipe: &Recipe) -> Result<Option<Action>> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let (repo, repo_ref) = (&recipe.repo, &recipe.repo_ref);
    if repo.mode.allows_writes() {
        return Ok(None);
    }
    let conds = existing_conditions(backup);
    let conditions = io::upsert_gate(
        &conds,
        &kopiur_api::gates::REPOSITORY_READ_ONLY_GATE,
        &readonly_backup_message(&repo_ref.name),
        backup.meta().generation,
    );
    // Guard the write so the Event + counter + warn fire once per real
    // transition, not on every watch-desync replay of an already-Failed
    // Snapshot (the message is stable, so a repeat is a true no-op).
    let current = serde_json::to_value(&backup.status).ok();
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "phase": "Failed", "conditions": conditions }),
    )
    .await?;
    if wrote {
        ctx.metrics
            .inc_backup_refused(namespace, name, crate::consts::REPOSITORY_READ_ONLY_REASON);
        io::publish_warning_event(
            ctx,
            backup,
            crate::consts::REPOSITORY_READ_ONLY_REASON,
            "RefuseBackupReadOnlyRepository",
            &readonly_backup_message(&repo_ref.name),
        )
        .await;
        tracing::warn!(backup = %name, repository = %repo_ref.name, "refusing backup: repository is ReadOnly");
    }
    Ok(Some(Action::await_change()))
}

/// Hold the launch while the repository is unavailable.
async fn hold_unavailable_repository(pass: &Pass<'_>, recipe: &Recipe) -> Result<Option<Action>> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let repo_ref = &recipe.repo_ref;
    // Don't launch a mover Job against an unreachable repository (`phase != Ready`):
    // the pod would only fail on `kopia repository connect`. Hold the Snapshot in
    // `Pending` and requeue until the repository's own reconcile marks it `Ready`.
    // Same gate Maintenance, `SnapshotPolicy`, and `RepositoryReplication` apply.
    // A store-backed point read (#382 M2) — independent of preflight, so it's
    // evaluated FIRST and the repository-not-ready reason is always surfaced
    // before any preflight machinery. A stale not-Ready hit heals at this
    // gate's own 15s requeue below (see `io::repository_availability_cached`).
    // #689: a SUSPENDED repository holds the launch too (its phase can still
    // read `Ready`), parked under its own `RepositorySuspended` reason; the
    // same requeue resumes the backup once the repository is unsuspended.
    let availability = io::repository_availability_cached(ctx, repo_ref, namespace).await?;
    if let Some((reason, message)) = repository_launch_hold(availability, repo_ref, namespace) {
        let current = serde_json::to_value(&backup.status).ok();
        io::patch_status_if_changed(
            api,
            name,
            current.as_ref(),
            snapshot_ready_status(backup, SnapshotPhase::Pending, reason, &message),
        )
        .await?;
        return Ok(Some(Action::requeue(Duration::from_secs(15))));
    }
    Ok(None)
}

/// Backup preflight (`spec.preflight`, opt-in): the user's CEL preconditions must
/// all hold before the mover Job launches. Evaluated only at FIRST launch
/// (`None`/`Pending`) — a `Running` snapshot whose Job vanished resumes, never
/// re-gated. A failing check holds the Snapshot `Pending` (`PreflightFailed`) and,
/// once `spec.preflight.timeout` elapses from `status.preflightSince`, fails it
/// (bounded so scheduled backups don't pile up `Pending` CRs). `preflight` is the
/// single source of truth here — bound once, so `pf_inputs` is a plain value.
async fn gate_preflight(pass: &Pass<'_>, recipe: &Recipe) -> Result<Option<Action>> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let repo_ref = &recipe.repo_ref;
    let Some(pf) = recipe
        .config
        .spec
        .preflight
        .as_ref()
        .filter(|p| !p.checks.is_empty())
        .filter(|_| should_run_preflight(backup.status.as_ref().and_then(|s| s.phase.as_ref())))
    else {
        return Ok(None);
    };
    let now = chrono::Utc::now();
    if let Some(action) = await_maintenance_cache(pass).await? {
        return Ok(Some(action));
    }
    // The gather (which clones the Maintenance store for recency) runs only here,
    // so the common no-preflight backup never pays for it.
    let (pf_inputs, _ready) = io::gather_preflight_inputs(ctx, repo_ref, namespace, now).await?;
    // First failing check (AND semantics). Distinguish a check that returned
    // `false` (precondition unmet) from one that ERRORED (couldn't be evaluated
    // against live state) — the latter is a config/transient fault, surfaced
    // distinctly so it's diagnosable from the CR, not silently merged into "unmet".
    let failed =
        pf.checks.iter().find_map(
            |c| match kopiur_api::eval_preflight_expr(&c.expr, &pf_inputs) {
                Ok(true) => None,
                Ok(false) => Some((c, None)),
                Err(e) => Some((c, Some(e))),
            },
        );
    if let Some((check, eval_err)) = failed {
        return preflight_failed(pass, pf, check, eval_err, now)
            .await
            .map(Some);
    }
    // All checks passed. Clear the one-shot deadline anchor so a *later* failing
    // episode (e.g. this Snapshot is held `Pending` again by a downstream gate
    // like missing credentials, then a check flaps back) starts with a fresh
    // timeout budget instead of the stale anchor from this episode.
    if backup
        .status
        .as_ref()
        .and_then(|s| s.preflight_since.as_ref())
        .is_some()
    {
        io::patch_status(api, name, serde_json::json!({ "preflightSince": null })).await?;
    }
    Ok(None)
}

/// Maintenance recency is read from the shared informer; a not-yet-synced
/// (cold/empty) store would fail closed and could spuriously block a
/// maintenance-gated check. Surface the wait so a never-syncing informer
/// (e.g. missing RBAC on `Maintenance`) is diagnosable, not a silent stall.
async fn await_maintenance_cache(pass: &Pass<'_>) -> Result<Option<Action>> {
    let (ctx, backup, api, _, name) = pass.parts();
    if ctx
        .maintenance_synced
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Ok(None);
    }
    let current = serde_json::to_value(&backup.status).ok();
    io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        snapshot_ready_status(
            backup,
            SnapshotPhase::Pending,
            crate::consts::PREFLIGHT_WAITING_REASON,
            "waiting for the Maintenance cache to sync before evaluating preflight checks",
        ),
    )
    .await?;
    Ok(Some(Action::requeue(Duration::from_secs(5))))
}

/// A preflight check failed (or could not be evaluated): hold `Pending`, or fail
/// terminally once the preflight timeout has elapsed.
async fn preflight_failed(
    pass: &Pass<'_>,
    pf: &kopiur_api::preflight::PreflightSpec,
    check: &kopiur_api::preflight::PreflightCheck,
    eval_err: Option<kopiur_api::ValidationError>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    // Resolve the timeout: absent ⇒ default; parsed-zero ⇒ indefinite.
    let timeout = kopiur_api::resolve_timeout(
        pf.timeout.as_deref(),
        crate::consts::DEFAULT_PREFLIGHT_TIMEOUT,
    );
    // Anchor the deadline on the FIRST failing reconcile (carried forward),
    // so the timeout budget covers preflight only, not the earlier
    // repository-not-Ready wait. Stamp it ONCE (only when newly failing) so a
    // later reconcile can't push the deadline forward.
    let prior_since = backup
        .status
        .as_ref()
        .and_then(|s| s.preflight_since.clone());
    let newly_failing = prior_since.is_none();
    let since = prior_since.unwrap_or_else(|| now.to_rfc3339());
    let expired = preflight_expired(Some(&since), timeout, now);
    // Deterministic message (no volatile CEL error text → no status churn).
    // An eval error gets its own message and a WARN log carries the detail.
    let msg = match (&eval_err, &check.message) {
        (Some(_), _) => format!(
            "preflight check {:?} could not be evaluated (see operator logs)",
            check.name
        ),
        (None, Some(m)) => format!("preflight check {:?} not satisfied: {m}", check.name),
        (None, None) => format!("preflight check {:?} not satisfied", check.name),
    };
    if let Some(e) = &eval_err {
        tracing::warn!(backup = %name, check = %check.name, error = %e, "preflight check could not be evaluated");
    }
    let phase = if expired {
        SnapshotPhase::Failed
    } else {
        SnapshotPhase::Pending
    };
    let mut status =
        snapshot_ready_status(backup, phase, crate::consts::PREFLIGHT_FAILED_REASON, &msg);
    if newly_failing {
        status["preflightSince"] = serde_json::Value::String(since);
    }
    let current = serde_json::to_value(&backup.status).ok();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), status).await?;
    // Preflight timed out ⇒ terminal Failed. This write set `Stalled=True`, so
    // count once here (guarded by the real transition); TerminalFailed won't
    // re-count it.
    if expired && wrote {
        ctx.metrics
            .inc_snapshot_completed("failed", namespace, backup_policy(backup));
    }
    Ok(if expired {
        Action::await_change()
    } else {
        Action::requeue(Duration::from_secs(30))
    })
}
