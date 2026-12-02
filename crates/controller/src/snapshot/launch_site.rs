//! Where a launch's mover runs: in the workload namespace, or centrally in the
//! operator namespace when the repository asks for it — decided once, confirmed
//! against the live object, and pinned before anything is created there.

use std::time::Duration;

use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::RepositoryRef;
use kopiur_api::snapshot::SnapshotPhase;
use kopiur_api::{Snapshot, SnapshotPolicy};

use kopiur_mover::workspec::{MoverWorkSpec, Operation};

use crate::consts::SOURCE_STAGED_CONDITION;
use crate::context::Context;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::jobs::VolumeMountSpec;

use super::{Pass, Recipe, Step, backup_policy, snapshot_ready_status_with_condition};

/// How soon to look again when the cached Snapshot lags this run's own writes
/// (its central pin, or the Job the previous pass created).
pub(super) const STALE_PIN_REQUEUE: Duration = Duration::from_secs(2);

/// Whether this run has begun staging its source. `status.staged` is stamped only
/// once the stage is Ready; while the stage is still being cut, the `SourceStaged`
/// condition is the evidence that one exists.
pub(crate) fn stage_started(status: Option<&kopiur_api::snapshot::SnapshotStatus>) -> bool {
    status.is_some_and(|s| {
        s.staged.is_some()
            || s.conditions
                .iter()
                .any(|c| c.type_ == SOURCE_STAGED_CONDITION)
    })
}

/// Whether a cached Snapshot in this phase can predate its own central pin.
///
/// The pin is written at launch, before the Job exists. Every later phase is
/// written after it, so a cache that shows one of those also shows the pin. Only
/// a run that had not visibly launched yet can be hiding one.
pub(crate) fn pin_may_be_unseen(phase: Option<&SnapshotPhase>) -> bool {
    match phase {
        None | Some(SnapshotPhase::Pending | SnapshotPhase::Unknown(_)) => true,
        Some(
            SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged,
        ) => false,
    }
}

/// Decide where this launch's mover runs. The mover SITE is decided first
/// (before the pool gate), because the pool's ledger key is the Job's
/// namespace/name, and a refusal here is as side-effect-free as a park.
///
/// The cached Snapshot can predate this run's own pin, written a moment ago by
/// a previous pass. Trusting it would skip the central Job lookup (`observe_mover_job`) and,
/// if the repository's `execution` changed in between, launch a second mover
/// beside the source. So an UNPINNED view is confirmed against the API server
/// before anything is decided from it; a pin, once seen, never changes.
pub(super) async fn confirm_launch_site(
    pass: &Pass<'_>,
    recipe: &Recipe,
) -> Result<Step<io::MoverSite>> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let pinned_site = &pass.pinned_site;
    let live = match pinned_site {
        io::MoverSite::Central(_) => None,
        io::MoverSite::InNamespace => match api.get_opt(name).await? {
            Some(live) => Some(live),
            // Deleted since this reconcile was queued.
            None => return Ok(Step::Stop(Action::await_change())),
        },
    };
    if let Some(action) = live
        .as_ref()
        .and_then(|l| live_view_holds(l, pinned_site, namespace, name))
    {
        return Ok(Step::Stop(action));
    }
    let launch_view = live.as_ref().unwrap_or(backup);
    let (config, repo, repo_ref) = (&recipe.config, &recipe.repo, &recipe.repo_ref);
    match launch_site(ctx, launch_view, config, repo, repo_ref, pinned_site) {
        Ok(site) => Ok(Step::Go(site)),
        Err((reason, message)) => {
            refuse_central_execution(ctx, backup, api, namespace, name, reason, &message)
                .await
                .map(Step::Stop)
        }
    }
}

/// Whether the LIVE object says this pass must not launch yet. Pure.
fn live_view_holds(
    live: &Snapshot,
    pinned_site: &io::MoverSite,
    namespace: &str,
    name: &str,
) -> Option<Action> {
    // Being deleted since this reconcile was queued: start nothing. The
    // deletion's own reconcile follows.
    if live.metadata.deletion_timestamp.is_some() {
        return Some(Action::requeue(STALE_PIN_REQUEUE));
    }
    let live_site = io::MoverSite::pinned(
        live.status.as_ref().and_then(|s| s.job.as_ref()),
        namespace,
        name,
    );
    // Come back once the cache has caught up with the pin.
    (live_site != *pinned_site).then(|| Action::requeue(STALE_PIN_REQUEUE))
}

/// Pin a central site BEFORE anything is created there: the pin is the only
/// record of where this run's Job and staged PVC are (they cannot carry an
/// owner reference), so cleanup must be able to find them from the first
/// object on.
pub(super) async fn pin_central_site(pass: &Pass<'_>, site: &io::MoverSite) -> Result<()> {
    if site != &pass.pinned_site
        && let Some(pin) = site.status_pin()
    {
        io::patch_status(&pass.api, &pass.name, serde_json::json!({ "job": pin })).await?;
    }
    Ok(())
}

/// Move a central run's source volume to [`io::CENTRAL_SOURCE_MOUNT_PATH`], and
/// point the mover at it.
///
/// The path the volume is mounted at and the path kopia walks are one field
/// pair that must agree. The path kopia RECORDS is a third, separate value:
/// `identity.source_path`, which the mover passes as `--override-source` and
/// keys the kopia policy on. It is left alone, so a central run records
/// `sourcePathOverride` or the default `/pvc/<name>` byte-for-byte as an
/// in-namespace run does. A stream source mounts nothing and is refused
/// before this point.
pub(super) fn mount_source_centrally(
    work_spec: &mut MoverWorkSpec,
    source_volume: Option<&mut VolumeMountSpec>,
) {
    let Some(volume) = source_volume else {
        return;
    };
    volume.mount_path = io::CENTRAL_SOURCE_MOUNT_PATH.to_string();
    if let Operation::Snapshot(op) = &mut work_spec.operation {
        op.source_path = io::CENTRAL_SOURCE_MOUNT_PATH.to_string();
    }
}

/// Where this run's mover should run: the pinned site if the run already
/// committed to one, else what the repository's `execution.mode` asks for.
/// `Err((reason, message))` refuses a central run this install or this source
/// cannot serve: never a silent fall back to the workload namespace, which is
/// the one place a `Central` repository promises not to run a mover.
pub(super) fn launch_site(
    ctx: &Context,
    backup: &Snapshot,
    config: &SnapshotPolicy,
    repo: &ResolvedRepository,
    repo_ref: &RepositoryRef,
    pinned: &io::MoverSite,
) -> std::result::Result<io::MoverSite, (&'static str, String)> {
    if !io::wants_central(
        pinned,
        repo.execution,
        stage_started(backup.status.as_ref()),
    ) {
        return Ok(io::MoverSite::InNamespace);
    }
    // Re-checked for a pinned run too: the recipe may have been edited since.
    let source = backup.spec.source.as_ref();
    let central_source = match kopiur_api::expand::effective_source(config, source) {
        Ok(eff) => io::CentralSource::of(&eff, source.and_then(|s| s.group.as_ref()).is_some()),
        // The launch path reports an unresolvable source itself, a few lines on.
        Err(_) => io::CentralSource::Nothing,
    };
    if let Some(refusal) =
        io::central_source_refusal(config.spec.copy_method, central_source, &repo_ref.name)
    {
        return Err(refusal);
    }
    if let Some(refusal) = io::central_repo_mount_refusal(
        io::filesystem_repo_path(&repo.backend).as_deref(),
        &repo_ref.name,
    ) {
        return Err(refusal);
    }
    // A central mover takes the repository's Secrets and volumes from the
    // operator namespace by name, so only a ClusterRepository may name them. A
    // pin outlives an edit of the policy's repository, hence the check here.
    match repo.kind {
        kopiur_api::common::RepositoryKind::ClusterRepository => {}
        kopiur_api::common::RepositoryKind::Repository => {
            return Err((
                io::REASON_CENTRAL_UNSUPPORTED,
                format!(
                    "this backup was started centrally, but its repository now resolves to the \
                     namespaced Repository `{}`. Central execution only serves a \
                     ClusterRepository, because the mover takes the repository's Secrets and \
                     volumes from the operator namespace. Fix: point the SnapshotPolicy back at \
                     the ClusterRepository. The next scheduled run (or a new Snapshot) retries",
                    repo_ref.name
                ),
            ));
        }
    }
    match pinned {
        io::MoverSite::Central(_) => Ok(pinned.clone()),
        io::MoverSite::InNamespace => io::central_site_for(
            ctx.operator_namespace.as_deref(),
            matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
            &backup.namespace().unwrap_or_default(),
            &backup.name_any(),
        )
        .map(io::MoverSite::Central),
    }
}

/// Fail a Snapshot whose repository asks for central execution that cannot be
/// provided. Terminal, like a staging failure: a new Snapshot (the next
/// scheduled run) retries once the repository, the recipe, or the cluster is
/// fixed. Nothing has been created yet, so there is nothing to reap.
pub(super) async fn refuse_central_execution(
    ctx: &Context,
    backup: &Snapshot,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    reason: &'static str,
    message: &str,
) -> Result<Action> {
    let status = snapshot_ready_status_with_condition(
        backup,
        SnapshotPhase::Failed,
        reason,
        message,
        SOURCE_STAGED_CONDITION,
        false,
    );
    let current = serde_json::to_value(&backup.status).ok();
    if io::patch_status_if_changed(api, name, current.as_ref(), status).await? {
        io::publish_warning_event(
            ctx,
            backup,
            reason,
            crate::consts::FIX_CENTRAL_EXECUTION_ACTION,
            message,
        )
        .await;
        tracing::warn!(backup = %name, reason, "central execution refused: {message}");
        ctx.metrics
            .inc_snapshot_completed("failed", namespace, backup_policy(backup));
    }
    Ok(Action::await_change())
}
