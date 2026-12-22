//! First launch of a backup run: everything the reconcile does once the
//! Snapshot is a live run with no mover Job yet. [`launch_run`] resolves the
//! recipe, clears the side-effect-free gates, and takes a pool slot;
//! [`launch_admitted`] then walks the admitted run through identity, the mover
//! securityContext, credentials, hooks, and staging to the Job itself.
//!
//! The order of those steps IS the contract (#464, #194): see the comments on
//! each step, and `io::tests::work_gate_parks`, which pins it.

use kube::runtime::controller::Action;

use kopiur_api::common::RepositoryRef;
use kopiur_api::{Origin, SnapshotPolicy};

use kopiur_mover::workspec::MoverWorkSpec;

use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::jobs::VolumeMountSpec;

use super::{
    MoverJobParts, Pass, PoolGate, assess_launch_security, build_backup_run, confirm_launch_site,
    create_mover_job, gate_privileged_mover, mount_source_centrally, pin_central_site, pool_gate,
    pre_launch_holds, prepare_mover_identity, resolve_launch_creds, resolve_launch_mover,
    resolve_launch_recipe, run_pre_hooks_once, stage_source, stamp_recorded_meta,
};

/// One launch step's verdict: carry on with the value, or end the pass with
/// this `Action`.
pub(super) enum Step<T> {
    Go(T),
    Stop(Action),
}

/// The recipe one launch runs, resolved ONCE and threaded through every gate.
pub(super) struct Recipe {
    pub(super) config: SnapshotPolicy,
    /// The EFFECTIVE repository this child runs against (the mint-time pin for
    /// a multi-repo fan-out child; the recipe's single ref otherwise) — the one
    /// decision `resolve_recipe` already made, reused for every gate of the launch,
    /// including the preflight gather (audit M8: the CHILD's repo, never a
    /// policy-level guess).
    pub(super) repo_ref: RepositoryRef,
    pub(super) repo: ResolvedRepository,
}

/// A run admitted past every side-effect-free gate: its recipe, the mover site
/// it launches on, whether a standing pool park must be healed in the
/// Job-creation patch (see [`fold_slot_heal`]), and its pool reservation.
pub(super) struct Admitted {
    pub(super) recipe: Recipe,
    pub(super) site: io::MoverSite,
    pub(super) slot_heal: bool,
    /// The pool RESERVATION (`None` on an uncapped repository). It holds this
    /// run's claim on the repository from the admission decision on, so a
    /// concurrently reconciling Snapshot cannot LIST a pool that does not yet
    /// show us. Every exit that created no Job — including the `?`s —
    /// releases it by dropping this struct; `create_mover_job` calls
    /// [`crate::pool::AdmissionGuard::created`] once the Job exists, which
    /// keeps the slot until a LIST shows the Job.
    pub(super) slot: Option<crate::pool::AdmissionGuard>,
}

/// No Job yet: resolve the recipe, clear the pre-launch gates, take a pool
/// slot, and launch.
pub(super) async fn launch_run(pass: &Pass<'_>, origin: Origin) -> Result<Action> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let recipe = resolve_launch_recipe(pass).await?;
    if let Some(action) = pre_launch_holds(pass, &recipe).await? {
        return Ok(action);
    }
    // Repository mover-Job pool gate (`spec.concurrency.maxConcurrentJobs` +
    // the KOPIUR_MAX_CONCURRENT_JOBS backstop). Placed HERE, immediately after
    // preflight and BEFORE `build_backup_run`, because this is the last point in
    // the launch path with ZERO external side effects. Everything after it
    // (`launch_admitted`) acquires something a parked run would strand for an unbounded time:
    // projected credential Secrets, a quiesced database, a CSI VolumeSnapshot
    // and its staged PVC. Gating Job CREATION is the whole design — a parked run
    // takes no locks and holds no resources, it simply is not started yet.
    // The reservation the gate hands back travels in `Admitted::slot` (see its
    // doc) to the Job's creation in `create_mover_job`.
    let site = match confirm_launch_site(pass, &recipe).await? {
        Step::Go(site) => site,
        Step::Stop(action) => return Ok(action),
    };
    // The pool's ledger key: the namespace/name `apply_mover_objects` creates the
    // Job under (in `create_mover_job`), which is what lets the ledger sweep recognize it.
    let pool_job = crate::pool::job_key(site.namespace(namespace), &site.job_name(name));
    let (repo_ref, repo) = (&recipe.repo_ref, &recipe.repo);
    let (slot_heal, slot) =
        match pool_gate(ctx, api, backup, name, &pool_job, repo_ref, repo).await? {
            PoolGate::Parked(action) => return Ok(action),
            PoolGate::Admit { heal, reservation } => (heal, reservation),
        };
    pin_central_site(pass, &site).await?;
    let admitted = Admitted {
        recipe,
        site,
        slot_heal,
        slot,
    };
    launch_admitted(pass, origin, &admitted).await
}

/// Launch a run the pool admitted. Every step either hands its product to the
/// next or ends the pass — with an `Action`, or an `Err` the error policy
/// classifies. The caller still holds the pool reservation throughout.
async fn launch_admitted(pass: &Pass<'_>, origin: Origin, admitted: &Admitted) -> Result<Action> {
    let (mut work_spec, mut source_volume, repo_volume) = plan_backup_run(pass, admitted)?;
    let mover_identity = prepare_mover_identity(pass, admitted, &work_spec).await?;
    let mover = resolve_launch_mover(pass, &admitted.recipe, source_volume.as_ref()).await?;
    let recorded = stamp_recorded_meta(&mut work_spec, &mover)?;
    gate_privileged_mover(pass, admitted, &mover).await?;
    assess_launch_security(pass, &mover, source_volume.as_ref()).await;
    let owner = io::owner_ref_for(pass.backup, "Snapshot")?;
    let creds_secrets = resolve_launch_creds(pass, admitted, &owner).await?;
    if let Some(action) = run_pre_hooks_once(pass, &admitted.recipe.config, &owner).await? {
        return Ok(action);
    }
    let staged_claim = match stage_source(pass, admitted, &owner, &mut source_volume).await? {
        Step::Go(claim) => claim,
        Step::Stop(action) => return Ok(action),
    };
    let parts = MoverJobParts {
        work_spec,
        source_volume,
        repo_volume,
        creds_secrets,
        owner,
        mover,
        mover_identity,
        recorded,
        staged_claim,
    };
    create_mover_job(pass, origin, admitted, parts).await
}

/// Build the run's work spec and volume mounts, moving the source volume for a
/// central run.
fn plan_backup_run(
    pass: &Pass<'_>,
    admitted: &Admitted,
) -> Result<(
    MoverWorkSpec,
    Option<VolumeMountSpec>,
    Option<VolumeMountSpec>,
)> {
    let (_, backup, _, namespace, name) = pass.parts();
    let (config, repo, site) = (
        &admitted.recipe.config,
        &admitted.recipe.repo,
        &admitted.site,
    );
    let (mut work_spec, mut source_volume, repo_volume, _) =
        build_backup_run(backup, config, repo, namespace, name)?;
    if let io::MoverSite::Central(_) = site {
        mount_source_centrally(&mut work_spec, source_volume.as_mut());
    }
    Ok((work_spec, source_volume, repo_volume))
}
